//! Timed Extended Finite State Machine (TEFSM) model checker & `invariants:` compiler.
//!
//! Pure-Rust formal verification engine for `ferrimock` state machines, timers,
//! declarative Tera guards, HTTP/MCP route bindings, and plain-English `invariants:`.
//!
//! Key capabilities:
//! - **TEFSM Compiler**: extracts `Machines`, per-state & global edges (respecting
//!   shadowing), `after:` timers, `State::empty`, declarative `guards:`, and route
//!   `when:`/`states:`/`fire:`/`on_conflict:` bindings.
//! - **Tera Guard AST Partitioning & Concrete Witness Synthesis**: parses boolean
//!   Tera guard expressions, partitions numeric/string/bool domains into boundary
//!   values, detects unsatisfiable (`V035`) and tautological (`V036`) guards, and
//!   synthesizes concrete JSON bodies, headers, and query params for runnable repros.
//! - **Zero-Config Built-In Proofs**: semantic unreachability (`V030`), non-terminal
//!   deadlock (`V031`), shadowed `after:` timers and autonomous/Zeno timer cycles
//!   (`V032`), and missing `when:`/`states:` handler arms (`V033`).
//! - **State-Space Exploration with Explosion Mitigation**: scalarset canonical
//!   symmetry reduction (`FxHashSet<u128>`), static partial-order reduction (POR),
//!   next-event clock-jump abstraction, minimal-length BFS safety search, and
//!   iterative Tarjan SCC liveness search with weak fairness of urgent timers.
//! - **Plain-English `invariants:` Compiler**: compiles `never` (including Past-LTL
//!   `A after B`), `always`, `precedes`, `eventually` (unbounded & bounded `within`),
//!   `terminal`, and `after` + `forbid_until`.
//! - **Quint Spec Exporter**: emits valid `.qnt` modules for external symbolic proofs.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt::Write as _;
use std::hash::{Hash, Hasher};

use ferrimock::config::invariants::{InvariantConfig, InvariantSeverity};
use ferrimock::config::matcher::HeaderMatchConfig;
use ferrimock::config::response::parse_duration;
use ferrimock::config::{MockCollectionConfig, MockConfig, machine_of};
use ferrimock::core::machine::{Edge, Machine, Machines};
use ferrimock::engine::MockRegistry;
use ferrimock::types::{
    BodySource, HeaderMatchPattern, MockDefinition, QueryMatchPattern, RequestContext, UrlPattern,
};
use rustc_hash::{FxHashMap, FxHashSet, FxHasher};
use serde_json::{Map as JsonMap, Value as JsonValue};

use crate::lattice::run_witness_against_mocks;
use crate::sfa::{ByteSet, Sfa, extract_named_capture_patterns};
use crate::verdict::{
    CheckCategory, CheckConfig, CheckFinding, ConcreteRequest, Counterexample, DiagnosticSeverity,
    FindingVerdict, TraceStep,
};

// ============================================================================
// Public Entrypoints & Output Types
// ============================================================================

/// Aggregated result of TEFSM machine and invariant model checking.
#[derive(Debug, Default)]
pub struct TefsmOutput {
    /// All diagnostic findings (violations, bounded-ok notices, unchecked obligations, info).
    pub findings: Vec<CheckFinding>,
    /// Number of properties mathematically proved over the full reachable state space.
    pub proved_count: usize,
    /// Number of properties verified up to exploration budget without finding a violation.
    pub bounded_ok_count: usize,
}

/// Run all zero-config TEFSM machine/timer proofs and compiled `invariants:` checks
/// against `registry` and any optional unlowered [`MockCollectionConfig`]s.
#[must_use]
pub fn check_machines_and_invariants(
    registry: &MockRegistry,
    configs: &[MockCollectionConfig],
    config: &CheckConfig,
) -> TefsmOutput {
    let mut output = TefsmOutput::default();
    let model = TefsmModel::from_registry(registry, configs);

    let explicitly_filtered =
        config.includes(CheckCategory::Machine) || config.includes(CheckCategory::Invariant);
    let run_machines = !explicitly_filtered || config.includes(CheckCategory::Machine);
    let run_invariants = !explicitly_filtered || config.includes(CheckCategory::Invariant);

    // Collect explicit terminal declarations per machine (used by V031)
    let explicit_terminals = collect_explicit_terminals(&model);

    let has_opaque_handlers = registry.get_enabled_mocks().iter().any(|m| {
        matches!(
            m.response.body,
            BodySource::Handler { .. } | BodySource::ForeignHandler(_)
        )
    });

    if run_machines {
        for machine in &model.machines {
            // 1. Guard satisfiability & tautology analysis (V035 / V036)
            check_machine_guards(machine, &mut output);

            // 2. Semantic reachability from initial state (V030)
            let reachable = compute_semantic_reachability(machine);
            check_semantic_unreachability(machine, &reachable, has_opaque_handlers, &mut output);

            // 3. Timer anomalies: shadowed timers & timer/Zeno cycles (V032)
            check_timer_anomalies(&model, machine, &reachable, config, registry, &mut output);

            // 4. Non-terminal deadlock freedom (V031)
            let terminals = explicit_terminals.get(&machine.name);
            check_non_terminal_deadlocks(
                &model,
                machine,
                &reachable,
                terminals,
                has_opaque_handlers,
                config,
                registry,
                &mut output,
            );
        }

        // 5. Missing `when:`/`states:` route handler arms (V033)
        check_missing_state_handlers(&model, config, registry, &mut output);
    }

    if run_invariants {
        for inv in &model.invariants {
            check_invariant(&model, inv, config, registry, &mut output);
        }
    }

    output
}

/// Translate all declared `Machines` and `invariants:` in `registry` into a valid
/// Quint (`.qnt`) module for external unbounded symbolic model checking (e.g. Apalache).
#[must_use]
pub fn export_quint(registry: &MockRegistry) -> String {
    let model = TefsmModel::from_registry(registry, &[]);
    export_quint_model(&model)
}

// ============================================================================
// Tera Guard Expression AST, Parser, Domain Partitioner & Witness Synthesizer
// ============================================================================

/// A canonical field path inside a Tera guard or invariant predicate
/// (e.g. `["body_json", "total"]`, `["headers", "x_role"]`, `["state"]`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FieldPath(pub Vec<String>);

impl FieldPath {
    #[must_use]
    pub fn display_dotted(&self) -> String {
        let mut out = String::new();
        for (i, seg) in self.0.iter().enumerate() {
            if seg.starts_with('[') && seg.ends_with(']') {
                out.push_str(seg);
            } else {
                if i > 0 {
                    out.push('.');
                }
                out.push_str(seg);
            }
        }
        out
    }

    #[must_use]
    pub fn is_state(&self) -> bool {
        self.0.len() == 1 && self.0.first().is_some_and(|s| s == "state")
    }
}

/// Ordered float wrapper enabling deterministic domain partitioning, hashing, and equality.
#[derive(Debug, Clone, Copy)]
pub struct OrderedFloat(pub f64);

impl OrderedFloat {
    #[must_use]
    fn canonical_bits(self) -> u64 {
        if self.0 == 0.0 {
            0.0_f64.to_bits()
        } else if self.0.is_nan() {
            f64::NAN.to_bits()
        } else {
            self.0.to_bits()
        }
    }
}

impl PartialEq for OrderedFloat {
    fn eq(&self, other: &Self) -> bool {
        self.canonical_bits() == other.canonical_bits()
    }
}

impl Eq for OrderedFloat {}

impl PartialOrd for OrderedFloat {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for OrderedFloat {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.0.total_cmp(&other.0)
    }
}

impl Hash for OrderedFloat {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.canonical_bits().hash(state);
    }
}

/// Concrete scalar value used during guard domain partitioning and witness synthesis.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum GuardVal {
    Int(i64),
    Float(OrderedFloat),
    Str(String),
    Bool(bool),
    Null,
}

impl GuardVal {
    #[must_use]
    pub fn to_json(&self) -> JsonValue {
        match self {
            Self::Int(n) => JsonValue::from(*n),
            Self::Float(f) => {
                serde_json::Number::from_f64(f.0).map_or(JsonValue::Null, JsonValue::Number)
            }
            Self::Str(s) => JsonValue::String(s.clone()),
            Self::Bool(b) => JsonValue::Bool(*b),
            Self::Null => JsonValue::Null,
        }
    }

    #[must_use]
    pub fn to_header_or_query_string(&self) -> String {
        match self {
            Self::Int(n) => n.to_string(),
            Self::Float(f) => f.0.to_string(),
            Self::Str(s) => s.clone(),
            Self::Bool(b) => b.to_string(),
            Self::Null => String::new(),
        }
    }

    #[must_use]
    fn as_f64(&self) -> Option<f64> {
        match self {
            Self::Int(n) =>
            {
                #[allow(clippy::cast_precision_loss)]
                Some(*n as f64)
            }
            Self::Float(f) => Some(f.0),
            Self::Str(_) | Self::Bool(_) | Self::Null => None,
        }
    }

    #[must_use]
    fn is_truthy(&self) -> bool {
        match self {
            Self::Bool(b) => *b,
            Self::Int(n) => *n != 0,
            Self::Float(f) => f.0 != 0.0 && !f.0.is_nan(),
            Self::Str(s) => !s.is_empty(),
            Self::Null => false,
        }
    }
}

/// Comparison operator in a guard or invariant predicate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CmpOp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

/// Atomic operand in a comparison expression.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GuardAtom {
    Field(FieldPath),
    Lit(GuardVal),
}

/// Parsed declarative Tera boolean guard / invariant expression AST.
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
        items: Vec<GuardVal>,
        negated: bool,
    },
    Defined {
        path: FieldPath,
        negated: bool,
    },
    Truthy(FieldPath),
    Not(Box<GuardExpr>),
    And(Box<GuardExpr>, Box<GuardExpr>),
    Or(Box<GuardExpr>, Box<GuardExpr>),
}

/// A concrete satisfying assignment from field paths to scalar witness values.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GuardWitnesses {
    pub assignments: BTreeMap<FieldPath, GuardVal>,
}

impl GuardWitnesses {
    /// Materialize this witness onto a [`ConcreteRequest`], populating JSON body,
    /// headers, query params, path captures, or method constraints as needed.
    pub fn apply_to_request(&self, req: &mut ConcreteRequest) {
        let mut body_root = JsonValue::Null;
        let mut has_body_field = false;
        let mut extra_query: Vec<(String, String)> = Vec::new();

        for (path, val) in &self.assignments {
            // `GuardVal::Null` represents `is undefined` in Tera guards: omit the key completely
            // instead of inserting a JSON `null` or empty string!
            if matches!(val, GuardVal::Null) {
                continue;
            }
            let Some(root) = path.0.first().map(String::as_str) else {
                continue;
            };
            match root {
                "body_json" => {
                    if let Some(rest) = path.0.get(1..)
                        && !rest.is_empty()
                    {
                        has_body_field = true;
                        insert_nested_json_value(&mut body_root, rest, val.to_json());
                    }
                }
                "headers" => {
                    if let Some(hdr_name) = path.0.get(1) {
                        let hdr_val = val.to_header_or_query_string();
                        if !req
                            .headers
                            .iter()
                            .any(|(k, _)| k.eq_ignore_ascii_case(hdr_name))
                        {
                            req.headers.push((hdr_name.clone(), hdr_val));
                        }
                    }
                }
                "query" => {
                    if let Some(q_name) = path.0.get(1) {
                        extra_query.push((q_name.clone(), val.to_header_or_query_string()));
                    }
                }
                "method" => {
                    if let GuardVal::Str(m) = val
                        && !m.is_empty()
                    {
                        req.method = m.to_ascii_uppercase();
                    }
                }
                _ => {}
            }
        }

        if has_body_field && let Ok(serialized) = serde_json::to_string(&body_root) {
            req.body = Some(serialized);
            if !req
                .headers
                .iter()
                .any(|(k, _)| k.eq_ignore_ascii_case("content-type"))
            {
                req.headers
                    .push(("content-type".to_string(), "application/json".to_string()));
            }
        }

        if !extra_query.is_empty() {
            let encoded: Vec<String> = extra_query
                .into_iter()
                .map(|(k, v)| format!("{}={}", urlencoding::encode(&k), urlencoding::encode(&v)))
                .collect();
            let sep = if req.url.contains('?') { '&' } else { '?' };
            req.url.push(sep);
            req.url.push_str(&encoded.join("&"));
        }
    }
}

fn parse_array_index_segment(seg: &str) -> Option<usize> {
    seg.strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .and_then(|s| s.parse::<usize>().ok())
}

fn insert_nested_json_value(slot: &mut JsonValue, path: &[String], value: JsonValue) {
    let Some((first, rest)) = path.split_first() else {
        *slot = value;
        return;
    };
    if let Some(idx) = parse_array_index_segment(first) {
        if !slot.is_array() {
            *slot = JsonValue::Array(Vec::new());
        }
        if let Some(arr) = slot.as_array_mut() {
            while arr.len() <= idx {
                arr.push(JsonValue::Null);
            }
            if let Some(elem) = arr.get_mut(idx) {
                if rest.is_empty() {
                    *elem = value;
                } else {
                    insert_nested_json_value(elem, rest, value);
                }
            }
        }
    } else {
        if !slot.is_object() {
            *slot = JsonValue::Object(JsonMap::new());
        }
        if let Some(map) = slot.as_object_mut() {
            if rest.is_empty() {
                map.insert(first.clone(), value);
            } else {
                let child = map.entry(first.clone()).or_insert(JsonValue::Null);
                insert_nested_json_value(child, rest, value);
            }
        }
    }
}

/// Static satisfiability classification of a guard expression.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GuardStatus {
    /// Guard is contingent: satisfiable with concrete witness AND falsifiable.
    Satisfiable(GuardWitnesses),
    /// Guard can never evaluate to `true` (dead transition).
    Unsatisfiable { detail: String },
    /// Guard is always `true` over its domain (redundant/tautological).
    Tautology(GuardWitnesses),
    /// Guard uses opaque callback or unsupported Tera expression syntax.
    Opaque { reason: String },
}

/// Full static analysis record for one named guard on a machine.
#[derive(Debug, Clone)]
pub struct GuardAnalysis {
    pub name: String,
    pub expr_source: Option<String>,
    pub parsed: Option<GuardExpr>,
    pub status: GuardStatus,
}

impl GuardAnalysis {
    #[must_use]
    pub fn is_unsatisfiable(&self) -> bool {
        matches!(self.status, GuardStatus::Unsatisfiable { .. })
    }

    #[must_use]
    pub fn witness(&self) -> Option<&GuardWitnesses> {
        match &self.status {
            GuardStatus::Satisfiable(w) | GuardStatus::Tautology(w) => Some(w),
            GuardStatus::Unsatisfiable { .. } | GuardStatus::Opaque { .. } => None,
        }
    }
}

/// Parse and analyze a declarative Tera boolean guard expression via domain partitioning.
#[must_use]
pub fn analyze_guard_expr(name: &str, expr: &str) -> GuardAnalysis {
    match parse_guard_expr(expr) {
        Ok(ast) => {
            let status = solve_guard_status(&ast);
            GuardAnalysis {
                name: name.to_string(),
                expr_source: Some(expr.to_string()),
                parsed: Some(ast),
                status,
            }
        }
        Err(reason) => GuardAnalysis {
            name: name.to_string(),
            expr_source: Some(expr.to_string()),
            parsed: None,
            status: GuardStatus::Opaque { reason },
        },
    }
}

// --- Lexer & Recursive-Descent Parser for Tera Boolean Guards ---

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
                                other => out.push(other),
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
                    "true" => Token::True,
                    "false" => Token::False,
                    "null" | "none" | "None" => {
                        return Err(format!(
                            "unsupported non-Tera literal `{word}` in guard (use `is defined` / `is undefined`)"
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
            GuardAtom::Lit(GuardVal::Bool(b)) => Ok(GuardExpr::BoolLit(b)),
            GuardAtom::Field(path) => Ok(GuardExpr::Truthy(path)),
            GuardAtom::Lit(other) => Ok(GuardExpr::BoolLit(other.is_truthy())),
        }
    }

    fn parse_atom(&mut self) -> Result<GuardAtom, String> {
        match self.bump() {
            Some(Token::Int(n)) => Ok(GuardAtom::Lit(GuardVal::Int(n))),
            Some(Token::Float(f)) => Ok(GuardAtom::Lit(GuardVal::Float(OrderedFloat(f)))),
            Some(Token::Str(s)) => Ok(GuardAtom::Lit(GuardVal::Str(s))),
            Some(Token::True) => Ok(GuardAtom::Lit(GuardVal::Bool(true))),
            Some(Token::False) => Ok(GuardAtom::Lit(GuardVal::Bool(false))),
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

    fn parse_list_literal(&mut self) -> Result<Vec<GuardVal>, String> {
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

// --- Domain Partitioning & Satisfiability Solver ---

#[derive(Debug, Default)]
struct DomainHints {
    ints: BTreeSet<i64>,
    floats: BTreeSet<OrderedFloat>,
    strings: BTreeSet<String>,
    bools: bool,
    nulls: bool,
    numeric_ordered: bool,
}

fn collect_domain_hints(
    expr: &GuardExpr,
    hints: &mut BTreeMap<FieldPath, DomainHints>,
    linked_pairs: &mut Vec<(FieldPath, FieldPath)>,
) {
    match expr {
        GuardExpr::BoolLit(_) => {}
        GuardExpr::Truthy(p) => {
            hints.entry(p.clone()).or_default().bools = true;
        }
        GuardExpr::Defined { path, .. } => {
            let h = hints.entry(path.clone()).or_default();
            h.nulls = true;
            h.bools = true;
        }
        GuardExpr::Compare { lhs, op, rhs } => {
            let is_ord = matches!(op, CmpOp::Lt | CmpOp::Le | CmpOp::Gt | CmpOp::Ge);
            match (lhs, rhs) {
                (GuardAtom::Field(p), GuardAtom::Lit(v))
                | (GuardAtom::Lit(v), GuardAtom::Field(p)) => {
                    let h = hints.entry(p.clone()).or_default();
                    if is_ord {
                        h.numeric_ordered = true;
                    }
                    record_val_hint(h, v);
                }
                (GuardAtom::Field(p1), GuardAtom::Field(p2)) => {
                    let h1 = hints.entry(p1.clone()).or_default();
                    if is_ord {
                        h1.numeric_ordered = true;
                    }
                    let h2 = hints.entry(p2.clone()).or_default();
                    if is_ord {
                        h2.numeric_ordered = true;
                    }
                    if p1 != p2 {
                        linked_pairs.push((p1.clone(), p2.clone()));
                    }
                }
                (GuardAtom::Lit(_), GuardAtom::Lit(_)) => {}
            }
        }
        GuardExpr::In { lhs, items, .. } => {
            if let GuardAtom::Field(p) = lhs {
                let h = hints.entry(p.clone()).or_default();
                for v in items {
                    record_val_hint(h, v);
                }
            }
        }
        GuardExpr::Not(inner) => collect_domain_hints(inner, hints, linked_pairs),
        GuardExpr::And(a, b) | GuardExpr::Or(a, b) => {
            collect_domain_hints(a, hints, linked_pairs);
            collect_domain_hints(b, hints, linked_pairs);
        }
    }
}

fn record_val_hint(h: &mut DomainHints, val: &GuardVal) {
    match val {
        GuardVal::Int(n) => {
            h.ints.insert(*n);
        }
        GuardVal::Float(f) => {
            h.floats.insert(*f);
        }
        GuardVal::Str(s) => {
            h.strings.insert(s.clone());
        }
        GuardVal::Bool(_) => {
            h.bools = true;
        }
        GuardVal::Null => {
            h.nulls = true;
        }
    }
}

fn build_partitioned_domains(
    expr: &GuardExpr,
    fixed_state_domain: Option<&[String]>,
) -> Vec<(FieldPath, Vec<GuardVal>)> {
    let mut hints: BTreeMap<FieldPath, DomainHints> = BTreeMap::new();
    let mut linked_pairs: Vec<(FieldPath, FieldPath)> = Vec::new();
    collect_domain_hints(expr, &mut hints, &mut linked_pairs);

    // Propagate constants across variable-to-variable comparisons until fixpoint
    // (e.g. `a > 0 and b > a and c > b and d > c and d < 5`)
    if !linked_pairs.is_empty() {
        for _ in 0..=linked_pairs.len() {
            let mut changed = false;
            for (p1, p2) in &linked_pairs {
                let (ints1, floats1, strs1, bools1, ord1) = hints.get(p1).map_or_else(
                    || (Vec::new(), Vec::new(), Vec::new(), false, false),
                    |h| {
                        (
                            h.ints.iter().copied().collect(),
                            h.floats.iter().copied().collect(),
                            h.strings.iter().cloned().collect(),
                            h.bools,
                            h.numeric_ordered,
                        )
                    },
                );
                let (ints2, floats2, strs2, bools2, ord2) = hints.get(p2).map_or_else(
                    || (Vec::new(), Vec::new(), Vec::new(), false, false),
                    |h| {
                        (
                            h.ints.iter().copied().collect(),
                            h.floats.iter().copied().collect(),
                            h.strings.iter().cloned().collect(),
                            h.bools,
                            h.numeric_ordered,
                        )
                    },
                );
                if let Some(h1) = hints.get_mut(p1) {
                    let prev_len = h1.ints.len() + h1.floats.len() + h1.strings.len();
                    let prev_flags = (h1.bools, h1.numeric_ordered);
                    h1.ints.extend(ints2);
                    h1.floats.extend(floats2);
                    h1.strings.extend(strs2);
                    h1.bools |= bools2;
                    h1.numeric_ordered |= ord2;
                    if h1.ints.len() + h1.floats.len() + h1.strings.len() != prev_len
                        || (h1.bools, h1.numeric_ordered) != prev_flags
                    {
                        changed = true;
                    }
                }
                if let Some(h2) = hints.get_mut(p2) {
                    let prev_len = h2.ints.len() + h2.floats.len() + h2.strings.len();
                    let prev_flags = (h2.bools, h2.numeric_ordered);
                    h2.ints.extend(ints1);
                    h2.floats.extend(floats1);
                    h2.strings.extend(strs1);
                    h2.bools |= bools1;
                    h2.numeric_ordered |= ord1;
                    if h2.ints.len() + h2.floats.len() + h2.strings.len() != prev_len
                        || (h2.bools, h2.numeric_ordered) != prev_flags
                    {
                        changed = true;
                    }
                }
            }
            if !changed {
                break;
            }
        }
    }

    let num_numeric_vars = hints
        .values()
        .filter(|h| !h.floats.is_empty() || !h.ints.is_empty() || h.numeric_ordered)
        .count()
        .max(1);
    let subdivisions = num_numeric_vars + 2;

    let mut domains = Vec::with_capacity(hints.len());
    for (path, h) in hints {
        if path.is_state()
            && let Some(states) = fixed_state_domain
        {
            let vals = states.iter().cloned().map(GuardVal::Str).collect();
            domains.push((path, vals));
            continue;
        }

        let mut vals: Vec<GuardVal> = Vec::new();
        let has_floats = !h.floats.is_empty();
        let has_ints = !h.ints.is_empty();
        let has_strings = !h.strings.is_empty();

        if has_floats || has_ints || h.numeric_ordered {
            // Collect all numeric thresholds (both int and float)
            let mut boundaries: Vec<f64> = h.floats.iter().map(|f| f.0).collect();
            for &n in &h.ints {
                #[allow(clippy::cast_precision_loss)]
                boundaries.push(n as f64);
            }
            if boundaries.is_empty() {
                boundaries.push(0.0);
            }
            boundaries.sort_by(f64::total_cmp);
            boundaries.dedup();

            let mut int_cands: BTreeSet<i64> = BTreeSet::new();
            let mut float_cands: BTreeSet<OrderedFloat> = BTreeSet::new();

            // Generate enough distinct points below the minimum and above the maximum
            // to satisfy arbitrary multi-variable chains (`a < b < c < d`).
            if let Some(&min_b) = boundaries.first() {
                for step in 1..=subdivisions {
                    #[allow(clippy::cast_precision_loss)]
                    let v = min_b - (step as f64);
                    push_numeric_candidate(v, &mut int_cands, &mut float_cands);
                }
            }
            if let Some(&max_b) = boundaries.last() {
                for step in 1..=subdivisions {
                    #[allow(clippy::cast_precision_loss)]
                    let v = max_b + (step as f64);
                    push_numeric_candidate(v, &mut int_cands, &mut float_cands);
                }
            }

            // Include every boundary itself AND `(num_vars + 2)` interior points + exact midpoint
            // between every adjacent pair of thresholds!
            for (idx, &c) in boundaries.iter().enumerate() {
                push_numeric_candidate(c, &mut int_cands, &mut float_cands);
                if let Some(&next) = boundaries.get(idx + 1)
                    && (next - c) > f64::EPSILON
                {
                    // Exact midpoint (fixes e.g. `ratio > 0 and ratio < 1` -> 0.5)
                    let mid = f64::midpoint(c, next);
                    push_numeric_candidate(mid, &mut int_cands, &mut float_cands);

                    // `num_vars + 2` interior subdivisions (fixes multi-variable chains inside narrow intervals!)
                    #[allow(clippy::cast_precision_loss)]
                    let denom = (subdivisions + 1) as f64;
                    for step in 1..=subdivisions {
                        #[allow(clippy::cast_precision_loss)]
                        let pt = c + (next - c) * (step as f64) / denom;
                        push_numeric_candidate(pt, &mut int_cands, &mut float_cands);
                    }

                    // Also include up to `subdivisions` clean integers inside `(c, next)`
                    let first_int = c.floor() + 1.0;
                    for offset in 0..subdivisions {
                        #[allow(clippy::cast_precision_loss)]
                        let cand = first_int + (offset as f64);
                        if cand < next - f64::EPSILON {
                            push_numeric_candidate(cand, &mut int_cands, &mut float_cands);
                        } else {
                            break;
                        }
                    }
                }
            }

            // Prefer clean positive integers first (e.g. `1` for `total > 0`), then floats
            let mut ordered_ints: Vec<i64> = int_cands.into_iter().collect();
            ordered_ints.sort_by_key(|&n| (witness_int_rank(n), n));
            for n in ordered_ints {
                vals.push(GuardVal::Int(n));
            }
            let mut ordered_floats: Vec<OrderedFloat> = float_cands.into_iter().collect();
            ordered_floats.sort_by(|a, b| {
                witness_float_rank(a.0)
                    .cmp(&witness_float_rank(b.0))
                    .then_with(|| a.cmp(b))
            });
            for f in ordered_floats {
                vals.push(GuardVal::Float(f));
            }
        }

        if has_strings {
            for s in &h.strings {
                vals.push(GuardVal::Str(s.clone()));
            }
            let mut sentinel = "__other__".to_string();
            let mut suffix = 2usize;
            while h.strings.contains(&sentinel) {
                sentinel = format!("__other_{suffix}__");
                suffix += 1;
            }
            vals.push(GuardVal::Str(sentinel));
        }

        if h.bools {
            vals.push(GuardVal::Bool(true));
            vals.push(GuardVal::Bool(false));
        }

        if h.nulls {
            vals.push(GuardVal::Null);
        }

        if vals.is_empty() {
            vals.push(GuardVal::Int(1));
            vals.push(GuardVal::Int(0));
            vals.push(GuardVal::Str("__other__".to_string()));
            vals.push(GuardVal::Bool(true));
            vals.push(GuardVal::Bool(false));
        }

        domains.push((path, vals));
    }

    domains
}

fn push_numeric_candidate(
    v: f64,
    int_cands: &mut BTreeSet<i64>,
    float_cands: &mut BTreeSet<OrderedFloat>,
) {
    if !v.is_finite() {
        return;
    }
    if v.fract() == 0.0 && (-9_223_372_036_854_775_808.0..9_223_372_036_854_775_808.0).contains(&v)
    {
        #[allow(clippy::cast_possible_truncation)]
        int_cands.insert(v as i64);
    } else {
        float_cands.insert(OrderedFloat(v));
    }
}

const fn witness_int_rank(n: i64) -> u8 {
    if n > 0 {
        0
    } else if n == 0 {
        1
    } else {
        2
    }
}

fn witness_float_rank(f: f64) -> u8 {
    if f > 0.0 {
        0
    } else if f == 0.0 {
        1
    } else {
        2
    }
}

/// Evaluate a [`GuardExpr`] under a concrete variable assignment.
#[must_use]
pub fn eval_guard_expr(expr: &GuardExpr, env: &BTreeMap<FieldPath, GuardVal>) -> Option<bool> {
    match expr {
        GuardExpr::BoolLit(b) => Some(*b),
        GuardExpr::Truthy(path) => Some(env.get(path).is_some_and(GuardVal::is_truthy)),
        GuardExpr::Defined { path, negated } => {
            let is_def = env.get(path).is_some_and(|v| !matches!(v, GuardVal::Null));
            Some(if *negated { !is_def } else { is_def })
        }
        GuardExpr::Compare { lhs, op, rhs } => {
            let lv = resolve_atom(lhs, env)?;
            let rv = resolve_atom(rhs, env)?;
            Some(eval_cmp(&lv, *op, &rv))
        }
        GuardExpr::In {
            lhs,
            items,
            negated,
        } => {
            let lv = resolve_atom(lhs, env)?;
            let found = items.iter().any(|item| vals_equal(&lv, item));
            Some(if *negated { !found } else { found })
        }
        GuardExpr::Not(inner) => eval_guard_expr(inner, env).map(|b| !b),
        GuardExpr::And(a, b) => {
            let av = eval_guard_expr(a, env)?;
            if !av {
                return Some(false);
            }
            eval_guard_expr(b, env)
        }
        GuardExpr::Or(a, b) => {
            let av = eval_guard_expr(a, env)?;
            if av {
                return Some(true);
            }
            eval_guard_expr(b, env)
        }
    }
}

fn resolve_atom(atom: &GuardAtom, env: &BTreeMap<FieldPath, GuardVal>) -> Option<GuardVal> {
    match atom {
        GuardAtom::Lit(v) => Some(v.clone()),
        GuardAtom::Field(p) => env.get(p).cloned(),
    }
}

fn vals_equal(a: &GuardVal, b: &GuardVal) -> bool {
    match (a, b) {
        (GuardVal::Int(x), GuardVal::Int(y)) => x == y,
        (GuardVal::Float(x), GuardVal::Float(y)) => (x.0 - y.0).abs() <= f64::EPSILON,
        (GuardVal::Int(x), GuardVal::Float(y)) | (GuardVal::Float(y), GuardVal::Int(x)) => {
            #[allow(clippy::cast_precision_loss)]
            let xf = *x as f64;
            (xf - y.0).abs() <= f64::EPSILON
        }
        (GuardVal::Str(x), GuardVal::Str(y)) => x == y,
        (GuardVal::Bool(x), GuardVal::Bool(y)) => x == y,
        (GuardVal::Null, GuardVal::Null) => true,
        _ => false,
    }
}

fn eval_cmp(a: &GuardVal, op: CmpOp, b: &GuardVal) -> bool {
    match op {
        CmpOp::Eq => vals_equal(a, b),
        CmpOp::Ne => !vals_equal(a, b),
        CmpOp::Lt | CmpOp::Le | CmpOp::Gt | CmpOp::Ge => {
            if let (GuardVal::Int(x), GuardVal::Int(y)) = (a, b) {
                return match op {
                    CmpOp::Lt => x < y,
                    CmpOp::Le => x <= y,
                    CmpOp::Gt => x > y,
                    CmpOp::Ge => x >= y,
                    CmpOp::Eq | CmpOp::Ne => false,
                };
            }
            if let (Some(x), Some(y)) = (a.as_f64(), b.as_f64()) {
                return match op {
                    CmpOp::Lt => x < y,
                    CmpOp::Le => x <= y,
                    CmpOp::Gt => x > y,
                    CmpOp::Ge => x >= y,
                    CmpOp::Eq | CmpOp::Ne => false,
                };
            }
            if let (GuardVal::Str(x), GuardVal::Str(y)) = (a, b) {
                return match op {
                    CmpOp::Lt => x < y,
                    CmpOp::Le => x <= y,
                    CmpOp::Gt => x > y,
                    CmpOp::Ge => x >= y,
                    CmpOp::Eq | CmpOp::Ne => false,
                };
            }
            false
        }
    }
}

const MAX_GUARD_SEARCH_EVALS: usize = 65_536;

/// Three-valued partial evaluation under an incomplete assignment `env`:
/// returns `Some(b)` only when the truth value is already forced regardless of
/// unassigned variables, enabling exponential pruning in `backtrack_guard_search`.
fn eval_guard_partial(expr: &GuardExpr, env: &BTreeMap<FieldPath, GuardVal>) -> Option<bool> {
    match expr {
        GuardExpr::BoolLit(b) => Some(*b),
        GuardExpr::Truthy(path) => env.get(path).map(GuardVal::is_truthy),
        GuardExpr::Defined { path, negated } => {
            let v = env.get(path)?;
            let is_def = !matches!(v, GuardVal::Null);
            Some(if *negated { !is_def } else { is_def })
        }
        GuardExpr::Compare { lhs, op, rhs } => {
            let lv = resolve_atom(lhs, env)?;
            let rv = resolve_atom(rhs, env)?;
            Some(eval_cmp(&lv, *op, &rv))
        }
        GuardExpr::In {
            lhs,
            items,
            negated,
        } => {
            let lv = resolve_atom(lhs, env)?;
            let found = items.iter().any(|item| vals_equal(&lv, item));
            Some(if *negated { !found } else { found })
        }
        GuardExpr::Not(inner) => eval_guard_partial(inner, env).map(|b| !b),
        GuardExpr::And(a, b) => match (eval_guard_partial(a, env), eval_guard_partial(b, env)) {
            (Some(false), _) | (_, Some(false)) => Some(false),
            (Some(true), Some(true)) => Some(true),
            _ => None,
        },
        GuardExpr::Or(a, b) => match (eval_guard_partial(a, env), eval_guard_partial(b, env)) {
            (Some(true), _) | (_, Some(true)) => Some(true),
            (Some(false), Some(false)) => Some(false),
            _ => None,
        },
    }
}

/// Search partitioned variable domains for an assignment where `expr` evaluates to `want`.
fn find_assignment_for(
    expr: &GuardExpr,
    domains: &[(FieldPath, Vec<GuardVal>)],
    want: bool,
) -> Result<Option<GuardWitnesses>, &'static str> {
    if domains.is_empty() {
        let empty = BTreeMap::new();
        return Ok(if eval_guard_expr(expr, &empty) == Some(want) {
            Some(GuardWitnesses::default())
        } else {
            None
        });
    }

    let mut env = BTreeMap::new();
    let mut evals = 0usize;
    let mut found: Option<GuardWitnesses> = None;
    let exhausted =
        backtrack_guard_search(expr, domains, 0, want, &mut env, &mut evals, &mut found);
    if let Some(witness) = found {
        return Ok(Some(witness));
    }
    if exhausted {
        return Err("guard domain search budget exhausted");
    }
    Ok(None)
}

fn backtrack_guard_search(
    expr: &GuardExpr,
    domains: &[(FieldPath, Vec<GuardVal>)],
    depth: usize,
    want: bool,
    env: &mut BTreeMap<FieldPath, GuardVal>,
    evals: &mut usize,
    found: &mut Option<GuardWitnesses>,
) -> bool {
    if found.is_some() {
        return false;
    }
    if *evals >= MAX_GUARD_SEARCH_EVALS {
        return true;
    }
    let Some((path, vals)) = domains.get(depth) else {
        *evals += 1;
        if eval_guard_expr(expr, env) == Some(want) {
            *found = Some(GuardWitnesses {
                assignments: env.clone(),
            });
        }
        return false;
    };

    for val in vals {
        env.insert(path.clone(), val.clone());
        // Prune immediately when partial assignment already falsifies `want`
        if depth + 1 < domains.len()
            && let Some(forced) = eval_guard_partial(expr, env)
        {
            *evals += 1;
            if forced != want {
                continue;
            }
            // Forced to `want`: complete remaining unassigned vars with their first domain value
            let mut completed = env.clone();
            for (rem_path, rem_vals) in domains.get(depth + 1..).unwrap_or(&[]) {
                if let Some(first_v) = rem_vals.first() {
                    completed.insert(rem_path.clone(), first_v.clone());
                }
            }
            if eval_guard_expr(expr, &completed) == Some(want) {
                *found = Some(GuardWitnesses {
                    assignments: completed,
                });
                return false;
            }
        }
        let hit_cap = backtrack_guard_search(expr, domains, depth + 1, want, env, evals, found);
        if found.is_some() {
            return false;
        }
        if hit_cap {
            return true;
        }
    }
    env.remove(path);
    false
}

fn solve_guard_status(expr: &GuardExpr) -> GuardStatus {
    let domains = build_partitioned_domains(expr, None);
    let sat_true = find_assignment_for(expr, &domains, true);
    let sat_false = find_assignment_for(expr, &domains, false);

    match (sat_true, sat_false) {
        (Ok(Some(witness)), Ok(Some(_))) => GuardStatus::Satisfiable(witness),
        (Ok(Some(witness)), Ok(None)) => GuardStatus::Tautology(witness),
        (Ok(None), Ok(_)) => GuardStatus::Unsatisfiable {
            detail: "no assignment in partitioned boundary domains satisfies predicate".to_string(),
        },
        (Err(msg), _) | (_, Err(msg)) => GuardStatus::Opaque {
            reason: msg.to_string(),
        },
    }
}

/// Evaluate whether a predicate holds on a given machine state name, returning
/// an optional concrete witness for any non-state request fields referenced.
fn predicate_satisfiable_in_state(
    expr: &GuardExpr,
    state_name: &str,
    all_states: &[String],
    edge_guard: Option<&GuardExpr>,
) -> Option<GuardWitnesses> {
    let combined = match edge_guard {
        Some(g) => GuardExpr::And(Box::new(g.clone()), Box::new(expr.clone())),
        None => expr.clone(),
    };
    let mut domains = build_partitioned_domains(&combined, Some(all_states));
    // Pin `state` to `state_name`
    let state_path = FieldPath(vec!["state".to_string()]);
    if let Some((_, vals)) = domains.iter_mut().find(|(p, _)| *p == state_path) {
        *vals = vec![GuardVal::Str(state_name.to_string())];
    } else {
        domains.push((state_path, vec![GuardVal::Str(state_name.to_string())]));
    }
    find_assignment_for(&combined, &domains, true)
        .ok()
        .flatten()
}

// ============================================================================
// TEFSM Model Compiler & Route Binding Extractor
// ============================================================================

/// Compiled transition edge on a TEFSM state.
#[derive(Debug, Clone)]
pub struct CompiledEdge {
    pub event: String,
    pub target: usize,
    pub target_name: String,
    pub guard: Option<String>,
    pub from_global: bool,
}

/// Compiled `after:` timer transition on a TEFSM state.
#[derive(Debug, Clone)]
pub struct CompiledTimer {
    pub delay_ms: u64,
    pub target: usize,
    pub target_name: String,
}

/// Compiled TEFSM state node.
#[derive(Debug, Clone)]
pub struct CompiledState {
    pub idx: usize,
    pub name: String,
    pub empty: Vec<String>,
    pub edges: Vec<CompiledEdge>,
    pub timers: Vec<CompiledTimer>,
}

impl CompiledState {
    /// Minimum `after:` timer delay on this state, if any timers exist.
    #[must_use]
    pub fn min_timer_delay_ms(&self) -> Option<u64> {
        self.timers.iter().map(|t| t.delay_ms).min()
    }

    /// Active timers on this state (only timers matching the earliest deadline can fire).
    pub fn active_timers(&self) -> impl Iterator<Item = &CompiledTimer> {
        let min_d = self.min_timer_delay_ms();
        self.timers
            .iter()
            .filter(move |t| Some(t.delay_ms) == min_d)
    }
}

/// HTTP or MCP route bound to fire a machine event (`fire:` or template `machine_fire`).
#[derive(Debug, Clone)]
pub struct FireRouteBinding {
    pub mock_id: String,
    pub machine: String,
    pub event: String,
    pub key_expr: Option<String>,
    pub method: String,
    pub path_template: String,
    pub url_regex: Option<String>,
    pub capture_patterns: BTreeMap<String, String>,
    pub required_headers: Vec<(String, String)>,
    pub required_query: Vec<(String, String)>,
    pub has_on_conflict: bool,
    pub is_mcp: bool,
}

/// HTTP or MCP route branching on a machine's current state (`when:`/`states:` or template `machine_state`).
#[derive(Debug, Clone)]
pub struct StateBranchBinding {
    pub mock_id: String,
    pub machine: String,
    pub key_expr: Option<String>,
    pub method: String,
    pub path_template: String,
    pub url_regex: Option<String>,
    pub capture_patterns: BTreeMap<String, String>,
    pub covered_states: BTreeSet<String>,
    pub has_wildcard_else: bool,
}

/// A compiled Timed Extended Finite State Machine.
#[derive(Debug, Clone)]
pub struct CompiledMachine {
    pub name: String,
    pub is_drawn: bool,
    pub initial_state: usize,
    pub states: Vec<CompiledState>,
    pub state_index: FxHashMap<String, usize>,
    pub guards: BTreeMap<String, GuardAnalysis>,
    pub fire_routes: Vec<FireRouteBinding>,
    pub branch_routes: Vec<StateBranchBinding>,
}

impl CompiledMachine {
    /// Whether this machine has any HTTP/MCP `fire:` routes bound to it.
    #[must_use]
    pub fn has_fire_routes(&self) -> bool {
        !self.fire_routes.is_empty()
    }

    /// Find a route that fires `event` on this machine, if any.
    #[must_use]
    pub fn fire_route_for(&self, event: &str) -> Option<&FireRouteBinding> {
        self.fire_routes.iter().find(|r| r.event == event)
    }

    /// Whether an edge is semantically active (guard not unsatisfiable AND
    /// either no fire routes exist for this machine or a fire route binds this event).
    #[must_use]
    pub fn is_edge_active(&self, edge: &CompiledEdge) -> bool {
        if let Some(ref g) = edge.guard
            && self
                .guards
                .get(g)
                .is_some_and(GuardAnalysis::is_unsatisfiable)
        {
            return false;
        }
        !(self.has_fire_routes() && self.fire_route_for(&edge.event).is_none())
    }

    /// Active outgoing edges from `state_idx`.
    pub fn active_edges_from(&self, state_idx: usize) -> Vec<&CompiledEdge> {
        self.states
            .get(state_idx)
            .map_or_default(|s| s.edges.iter().filter(|e| self.is_edge_active(e)).collect())
    }

    /// All state names in declaration order.
    #[must_use]
    pub fn state_names(&self) -> Vec<String> {
        self.states.iter().map(|s| s.name.clone()).collect()
    }
}

/// Compiled system-wide TEFSM verification model extracted from a [`MockRegistry`]
/// and optional [`MockCollectionConfig`]s.
#[derive(Debug, Clone)]
pub struct TefsmModel {
    pub machines: Vec<CompiledMachine>,
    pub machine_index: FxHashMap<String, usize>,
    pub invariants: Vec<InvariantConfig>,
    pub max_instances_per_machine: usize,
}

impl TefsmModel {
    /// Compile all machines, guards, routes, and invariants from `registry` and `configs`.
    #[must_use]
    pub fn from_registry(registry: &MockRegistry, configs: &[MockCollectionConfig]) -> Self {
        let machines_store = registry.machines();

        // 1. Collect all declared machines (registry first, then any extra from configs)
        let mut raw_machines: BTreeMap<String, Machine> = BTreeMap::new();
        for name in machines_store.names() {
            if let Some(m) = machines_store.get(name.as_str()) {
                raw_machines.insert(name.to_string(), (*m).clone());
            }
        }
        for cfg in configs {
            if let Some(ref declared) = cfg.machines {
                for (name, mcfg) in declared {
                    if !raw_machines.contains_key(name)
                        && let Ok(built) = machine_of(mcfg)
                    {
                        raw_machines.insert(name.clone(), built);
                    }
                }
            }
        }

        // 2. Extract route bindings from unlowered `MockCollectionConfig`s AND lowered `MockDefinition`s
        let (all_fire_routes, all_branch_routes) = extract_route_bindings(registry, configs);

        // 3. Compile each machine
        let mut compiled_machines = Vec::with_capacity(raw_machines.len());
        let mut machine_index = FxHashMap::default();

        for (name, machine) in raw_machines {
            let compiled = compile_single_machine(
                &name,
                &machine,
                machines_store,
                &all_fire_routes,
                &all_branch_routes,
            );
            let idx = compiled_machines.len();
            machine_index.insert(name, idx);
            compiled_machines.push(compiled);
        }

        // 4. Collect & deduplicate invariants from registry + configs
        let mut invariants = Vec::new();
        let mut seen_ids: FxHashSet<String> = FxHashSet::default();
        for inv in registry.invariants() {
            if seen_ids.insert(inv.id.to_string()) {
                invariants.push(inv);
            }
        }
        for cfg in configs {
            for inv in &cfg.invariants {
                if seen_ids.insert(inv.id.to_string()) {
                    invariants.push(inv.clone());
                }
            }
        }

        Self {
            machines: compiled_machines,
            machine_index,
            invariants,
            max_instances_per_machine: 1,
        }
    }

    /// Override the number of instances per machine for multi-instance exploration.
    #[must_use]
    pub const fn with_max_instances(mut self, max_instances: usize) -> Self {
        self.max_instances_per_machine = if max_instances == 0 { 1 } else { max_instances };
        self
    }

    /// Lookup a compiled machine by name.
    #[must_use]
    pub fn machine(&self, name: &str) -> Option<&CompiledMachine> {
        let &idx = self.machine_index.get(name)?;
        self.machines.get(idx)
    }
}

fn compile_single_machine(
    name: &str,
    machine: &Machine,
    store: &Machines,
    all_fire_routes: &[FireRouteBinding],
    all_branch_routes: &[StateBranchBinding],
) -> CompiledMachine {
    let mut state_index = FxHashMap::default();
    for (idx, st) in machine.states().iter().enumerate() {
        state_index.insert(st.name.to_string(), idx);
    }

    // Collect runtime-known guard names (including registered callback/expr guards)
    let known_runtime_guards: FxHashSet<String> = store.guard_names(name).into_iter().collect();

    let mut guards: BTreeMap<String, GuardAnalysis> = BTreeMap::new();
    for (g_name, g_expr) in machine.guards() {
        guards.insert(
            g_name.to_string(),
            analyze_guard_expr(g_name.as_str(), g_expr.as_str()),
        );
    }

    let mut states = Vec::with_capacity(machine.states().len());
    for (idx, st) in machine.states().iter().enumerate() {
        let mut edges = Vec::new();
        let mut own_events: FxHashSet<String> = FxHashSet::default();

        for e in &st.on {
            own_events.insert(e.event.to_string());
            push_compiled_edge(
                e,
                false,
                &state_index,
                &known_runtime_guards,
                &mut guards,
                &mut edges,
            );
        }

        // Global edges not shadowed by this state's own edges
        for g_edge in machine.global() {
            if !own_events.contains(g_edge.event.as_str()) {
                push_compiled_edge(
                    g_edge,
                    true,
                    &state_index,
                    &known_runtime_guards,
                    &mut guards,
                    &mut edges,
                );
            }
        }

        let mut timers = Vec::new();
        for t in &st.after {
            if let Some(&target_idx) = state_index.get(t.target.as_str()) {
                let delay_ms = u64::try_from(t.after.as_millis()).unwrap_or(u64::MAX);
                timers.push(CompiledTimer {
                    delay_ms,
                    target: target_idx,
                    target_name: t.target.to_string(),
                });
            }
        }

        states.push(CompiledState {
            idx,
            name: st.name.to_string(),
            empty: st.empty.iter().map(ToString::to_string).collect(),
            edges,
            timers,
        });
    }

    let fire_routes: Vec<FireRouteBinding> = all_fire_routes
        .iter()
        .filter(|r| r.machine == name)
        .cloned()
        .collect();
    let branch_routes: Vec<StateBranchBinding> = all_branch_routes
        .iter()
        .filter(|r| r.machine == name)
        .cloned()
        .collect();

    CompiledMachine {
        name: name.to_string(),
        is_drawn: machine.is_drawn(),
        initial_state: 0,
        states,
        state_index,
        guards,
        fire_routes,
        branch_routes,
    }
}

fn push_compiled_edge(
    e: &Edge,
    from_global: bool,
    state_index: &FxHashMap<String, usize>,
    known_runtime_guards: &FxHashSet<String>,
    guards: &mut BTreeMap<String, GuardAnalysis>,
    edges: &mut Vec<CompiledEdge>,
) {
    let Some(&target_idx) = state_index.get(e.target.as_str()) else {
        return;
    };
    if let Some(ref g) = e.guard {
        let g_str = g.to_string();
        guards.entry(g_str.clone()).or_insert_with(|| {
            if known_runtime_guards.contains(&g_str) {
                GuardAnalysis {
                    name: g_str,
                    expr_source: None,
                    parsed: None,
                    status: GuardStatus::Opaque {
                        reason: "runtime-registered guard callback or expression".to_string(),
                    },
                }
            } else {
                GuardAnalysis {
                    name: g_str,
                    expr_source: None,
                    parsed: None,
                    status: GuardStatus::Unsatisfiable {
                        detail:
                            "guard is not defined on machine or registry (fails closed at runtime)"
                                .to_string(),
                    },
                }
            }
        });
    }
    edges.push(CompiledEdge {
        event: e.event.to_string(),
        target: target_idx,
        target_name: e.target.to_string(),
        guard: e.guard.as_ref().map(ToString::to_string),
        from_global,
    });
}

// --- Route Binding Extraction (Unlowered Configs + Lowered Registry Mocks) ---

fn extract_route_bindings(
    registry: &MockRegistry,
    configs: &[MockCollectionConfig],
) -> (Vec<FireRouteBinding>, Vec<StateBranchBinding>) {
    let mut fire_routes = Vec::new();
    let mut branch_routes = Vec::new();
    let mut seen_fire_mocks: FxHashSet<(String, String, String)> = FxHashSet::default();
    let mut seen_branch_mocks: FxHashSet<(String, String)> = FxHashSet::default();

    // 1. Direct extraction from unlowered `MockCollectionConfig`s
    for cfg in configs {
        if !cfg.enabled {
            continue;
        }
        for mock in &cfg.mocks {
            if !mock.enabled {
                continue;
            }
            extract_from_mock_config(
                mock,
                &mut fire_routes,
                &mut branch_routes,
                &mut seen_fire_mocks,
                &mut seen_branch_mocks,
            );
        }
    }

    // 2. Extraction from lowered `MockDefinition`s in `MockRegistry`
    let mut mocks = registry.get_all_mocks_in_registration_order();
    mocks.sort_by(|a, b| a.id.cmp(&b.id));
    for def in mocks {
        if !def.enabled {
            continue;
        }
        extract_from_mock_definition(
            &def,
            &mut fire_routes,
            &mut branch_routes,
            &mut seen_fire_mocks,
            &mut seen_branch_mocks,
        );
    }

    (fire_routes, branch_routes)
}

fn extract_from_mock_config(
    mock: &MockConfig,
    fire_routes: &mut Vec<FireRouteBinding>,
    branch_routes: &mut Vec<StateBranchBinding>,
    seen_fire: &mut FxHashSet<(String, String, String)>,
    seen_branch: &mut FxHashSet<(String, String)>,
) {
    let desc = describe_match_config(mock.match_config.as_ref());

    if let Some(ref fire) = mock.fire {
        let key = (
            mock.id.to_string(),
            fire.machine.clone(),
            fire.event.clone(),
        );
        if seen_fire.insert(key) {
            fire_routes.push(FireRouteBinding {
                mock_id: mock.id.to_string(),
                machine: fire.machine.clone(),
                event: fire.event.clone(),
                key_expr: fire.key.clone(),
                method: desc.method.clone(),
                path_template: desc.path_template.clone(),
                url_regex: desc.url_regex.clone(),
                capture_patterns: desc.capture_patterns.clone(),
                required_headers: desc.required_headers,
                required_query: desc.required_query,
                has_on_conflict: mock.on_conflict.is_some(),
                is_mcp: desc.is_mcp,
            });
        }
    }

    if let (Some(when), Some(states)) = (&mock.when, &mock.states) {
        let key = (mock.id.to_string(), when.machine.clone());
        if seen_branch.insert(key) {
            branch_routes.push(StateBranchBinding {
                mock_id: mock.id.to_string(),
                machine: when.machine.clone(),
                key_expr: when.key.clone(),
                method: desc.method,
                path_template: desc.path_template,
                url_regex: desc.url_regex,
                capture_patterns: desc.capture_patterns,
                covered_states: states.keys().cloned().collect(),
                has_wildcard_else: false,
            });
        }
    }
}

fn extract_from_mock_definition(
    def: &MockDefinition,
    fire_routes: &mut Vec<FireRouteBinding>,
    branch_routes: &mut Vec<StateBranchBinding>,
    seen_fire: &mut FxHashSet<(String, String, String)>,
    seen_branch: &mut FxHashSet<(String, String)>,
) {
    let BodySource::Template { ref source, .. } = def.response.body else {
        return;
    };

    let desc = describe_request_matcher(def);

    // Scan template for `machine_try_fire(...)` or `machine_fire(...)`
    for call in extract_tera_machine_fire_calls(source) {
        let key = (def.id.to_string(), call.machine.clone(), call.event.clone());
        if seen_fire.insert(key) {
            fire_routes.push(FireRouteBinding {
                mock_id: def.id.to_string(),
                machine: call.machine,
                event: call.event,
                key_expr: call.key_expr,
                method: desc.method.clone(),
                path_template: desc.path_template.clone(),
                url_regex: desc.url_regex.clone(),
                capture_patterns: desc.capture_patterns.clone(),
                required_headers: desc.required_headers.clone(),
                required_query: desc.required_query.clone(),
                has_on_conflict: source.contains("_fire_result"),
                is_mcp: desc.is_mcp,
            });
        }
    }

    // Scan template for `machine_state(machine="...", ...)` branching
    for branch in extract_tera_machine_state_branches(source) {
        let key = (def.id.to_string(), branch.machine.clone());
        if seen_branch.insert(key) {
            branch_routes.push(StateBranchBinding {
                mock_id: def.id.to_string(),
                machine: branch.machine,
                key_expr: branch.key_expr,
                method: desc.method.clone(),
                path_template: desc.path_template.clone(),
                url_regex: desc.url_regex.clone(),
                capture_patterns: desc.capture_patterns.clone(),
                covered_states: branch.covered_states,
                has_wildcard_else: branch.has_wildcard_else,
            });
        }
    }
}

struct ExtractedFireCall {
    machine: String,
    event: String,
    key_expr: Option<String>,
}

struct ExtractedStateBranch {
    machine: String,
    key_expr: Option<String>,
    covered_states: BTreeSet<String>,
    has_wildcard_else: bool,
}

fn extract_tera_machine_fire_calls(template: &str) -> Vec<ExtractedFireCall> {
    let mut results = Vec::new();
    for fn_name in ["machine_try_fire(", "machine_fire("] {
        let mut search_from = 0usize;
        while let Some(rel) = template.get(search_from..).and_then(|s| s.find(fn_name)) {
            let args_start = search_from + rel + fn_name.len();
            if let Some(args_slice) = extract_balanced_parens(template, args_start) {
                let machine = extract_named_string_arg(args_slice, "machine");
                let event = extract_named_string_arg(args_slice, "event");
                let key_expr = extract_named_raw_arg(args_slice, "key");
                if let (Some(m), Some(e)) = (machine, event) {
                    results.push(ExtractedFireCall {
                        machine: m,
                        event: e,
                        key_expr,
                    });
                }
            }
            search_from = args_start;
        }
    }
    results
}

fn extract_tera_machine_state_branches(template: &str) -> Vec<ExtractedStateBranch> {
    let mut results = Vec::new();
    let needle = "machine_state(";
    let mut search_from = 0usize;

    while let Some(rel) = template.get(search_from..).and_then(|s| s.find(needle)) {
        let call_start = search_from + rel;
        let args_start = call_start + needle.len();
        if let Some(args_slice) = extract_balanced_parens(template, args_start)
            && let Some(machine) = extract_named_string_arg(args_slice, "machine")
        {
            let key_expr = extract_named_raw_arg(args_slice, "key");
            // Identify bound variable name from `set <var> = machine_state(`
            let var_name = extract_assigned_var_before(template, call_start)
                .unwrap_or_else(|| "_at".to_string());

            let covered_states = extract_state_equality_arms(template, &var_name);
            let is_lowered_501 = template.contains("has no response for this state");
            let has_real_else = !is_lowered_501
                && (template.contains("{% else %}")
                    || template.contains("{%- else -%}")
                    || template.contains("{%- else %}")
                    || template.contains("{% else -%}"));

            // Only treat as a state-branching route if it actually branches on the state
            if !covered_states.is_empty() || is_lowered_501 {
                results.push(ExtractedStateBranch {
                    machine,
                    key_expr,
                    covered_states,
                    has_wildcard_else: has_real_else,
                });
            }
        }
        search_from = args_start;
    }

    results
}

fn extract_balanced_parens(src: &str, after_open_paren: usize) -> Option<&str> {
    let tail = src.get(after_open_paren..)?;
    let mut depth = 1usize;
    let mut in_quote: Option<char> = None;
    let mut escaped = false;

    for (offset, ch) in tail.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if let Some(q) = in_quote {
            if ch == '\\' {
                escaped = true;
            } else if ch == q {
                in_quote = None;
            }
            continue;
        }
        match ch {
            '"' | '\'' => in_quote = Some(ch),
            '(' => depth += 1,
            ')' => {
                depth -= 1;
                if depth == 0 {
                    return tail.get(..offset);
                }
            }
            _ => {}
        }
    }
    None
}

fn extract_named_string_arg(args: &str, name: &str) -> Option<String> {
    let raw = extract_named_raw_arg(args, name)?;
    let trimmed = raw.trim();
    let stripped = trimmed
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .or_else(|| {
            trimmed
                .strip_prefix('\'')
                .and_then(|s| s.strip_suffix('\''))
        })?;
    Some(stripped.replace("\\\"", "\"").replace("\\\\", "\\"))
}

fn extract_named_raw_arg(args: &str, name: &str) -> Option<String> {
    let pattern = format!("{name}=");
    let pos = args.find(&pattern)?;
    // Ensure boundary (start or separator before name)
    if pos > 0 {
        let prev = args.get(..pos).and_then(|s| s.chars().last());
        if prev.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_') {
            return None;
        }
    }
    let rest = args.get(pos + pattern.len()..)?;
    let mut in_quote: Option<char> = None;
    let mut escaped = false;
    let mut end = rest.len();
    for (idx, ch) in rest.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if let Some(q) = in_quote {
            if ch == '\\' {
                escaped = true;
            } else if ch == q {
                in_quote = None;
            }
            continue;
        }
        match ch {
            '"' | '\'' => in_quote = Some(ch),
            ',' => {
                end = idx;
                break;
            }
            _ => {}
        }
    }
    rest.get(..end).map(|s| s.trim().to_string())
}

fn extract_assigned_var_before(template: &str, call_start: usize) -> Option<String> {
    let prefix = template.get(..call_start)?;
    let eq_pos = prefix.rfind('=')?;
    let before_eq = prefix.get(..eq_pos)?.trim_end();
    let var = before_eq.split_whitespace().last()?;
    if var.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') && !var.is_empty() {
        Some(var.to_string())
    } else {
        None
    }
}

fn extract_state_equality_arms(template: &str, var_name: &str) -> BTreeSet<String> {
    let mut states = BTreeSet::new();
    let patterns = [format!("{var_name} == \""), format!("{var_name} == '")];
    for pat in &patterns {
        let quote = if pat.ends_with('"') { '"' } else { '\'' };
        let mut from = 0usize;
        while let Some(rel) = template.get(from..).and_then(|s| s.find(pat.as_str())) {
            let val_start = from + rel + pat.len();
            if let Some(rest) = template.get(val_start..)
                && let Some(end) = rest.find(quote)
                && let Some(state_str) = rest.get(..end)
            {
                states.insert(state_str.to_string());
                from = val_start + end + 1;
                continue;
            }
            break;
        }
    }
    states
}

struct RouteDescriptor {
    method: String,
    path_template: String,
    url_regex: Option<String>,
    capture_patterns: BTreeMap<String, String>,
    required_headers: Vec<(String, String)>,
    required_query: Vec<(String, String)>,
    is_mcp: bool,
}

fn describe_match_config(mc: Option<&ferrimock::config::MatchConfig>) -> RouteDescriptor {
    let Some(mc) = mc else {
        return RouteDescriptor {
            method: "POST".to_string(),
            path_template: "/".to_string(),
            url_regex: None,
            capture_patterns: BTreeMap::new(),
            required_headers: Vec::new(),
            required_query: Vec::new(),
            is_mcp: false,
        };
    };
    let method = mc
        .method
        .clone()
        .or_else(|| mc.methods.first().cloned())
        .unwrap_or_else(|| "POST".to_string())
        .to_ascii_uppercase();
    let path_template = mc
        .url
        .clone()
        .or_else(|| mc.urls.first().cloned())
        .unwrap_or_else(|| "/".to_string());
    let (url_regex, capture_patterns) = if let Some(re_src) = path_template
        .strip_prefix("regex:")
        .or_else(|| path_template.strip_prefix('~'))
    {
        (
            Some(re_src.to_string()),
            extract_named_capture_patterns(re_src),
        )
    } else {
        (None, BTreeMap::new())
    };
    let required_headers = mc
        .headers
        .iter()
        .filter_map(|(k, v)| match v {
            HeaderMatchConfig::Exact(s) => {
                if s.starts_with('~') || s == "!" {
                    None
                } else if s == "?" {
                    Some((k.clone(), "present".to_string()))
                } else {
                    Some((k.clone(), s.clone()))
                }
            }
        })
        .collect();
    let required_query = mc
        .query
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let is_mcp = mc.mcp.is_some();
    RouteDescriptor {
        method,
        path_template,
        url_regex,
        capture_patterns,
        required_headers,
        required_query,
        is_mcp,
    }
}

fn describe_request_matcher(def: &MockDefinition) -> RouteDescriptor {
    let method = def
        .request
        .methods
        .first()
        .map_or_else(|| "POST".to_string(), ToString::to_string);
    let first_pat = def.request.url_patterns.first();
    let (url_regex, capture_patterns) = match first_pat {
        Some(UrlPattern::Regex(re) | UrlPattern::HrefRegex(re)) => (
            Some(re.as_str().to_string()),
            extract_named_capture_patterns(re.as_str()),
        ),
        _ => (None, BTreeMap::new()),
    };
    let path_template = first_pat.map_or_else(|| "/".to_string(), synthesize_path_from_pattern);

    let required_headers = def
        .request
        .header_matchers
        .iter()
        .filter_map(|hm| match &hm.pattern {
            HeaderMatchPattern::Exact(value) => Some((hm.name.to_string(), value.clone())),
            HeaderMatchPattern::Present => Some((hm.name.to_string(), "present".to_string())),
            HeaderMatchPattern::Regex(_) | HeaderMatchPattern::Absent => None,
        })
        .collect();

    let required_query = def
        .request
        .query_matchers
        .iter()
        .filter_map(|qm| match &qm.pattern {
            QueryMatchPattern::Exact(value) => Some((qm.name.clone(), value.clone())),
            QueryMatchPattern::Present => Some((qm.name.clone(), "1".to_string())),
            QueryMatchPattern::Regex(_) | QueryMatchPattern::Absent => None,
        })
        .collect();

    let is_mcp = def.request.mcp_matcher.is_some();
    RouteDescriptor {
        method,
        path_template,
        url_regex,
        capture_patterns,
        required_headers,
        required_query,
        is_mcp,
    }
}

fn synthesize_path_from_pattern(pat: &UrlPattern) -> String {
    match pat {
        UrlPattern::Exact(s) | UrlPattern::Prefix(s) | UrlPattern::Suffix(s) => s.clone(),
        UrlPattern::Regex(re) | UrlPattern::HrefRegex(re) => {
            materialize_regex_path(re.as_str(), "ord-1")
        }
        UrlPattern::Glob(_) => "/item".to_string(),
    }
}

fn synthesize_instance_key_for_machine(machine: &CompiledMachine) -> String {
    let mut key_sfa: Option<Sfa> = None;
    let extract_cap_name = |key_expr: Option<&str>| -> Option<String> {
        let raw = key_expr?;
        let idx = raw.find("captures.")?;
        let rest = raw.get(idx + "captures.".len()..)?;
        let name: String = rest
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
            .collect();
        (!name.is_empty()).then_some(name)
    };

    let mut add_cap_regex = |re_src: &str| {
        if let Ok(sfa) = Sfa::from_regex(re_src, 4096) {
            key_sfa = Some(match key_sfa.take() {
                None => sfa,
                Some(prev) => prev.intersect(&sfa, 4096).unwrap_or(prev),
            });
        }
    };

    for r in &machine.fire_routes {
        if let Some(cap_name) = extract_cap_name(r.key_expr.as_deref()) {
            if let Some(re_src) = r.capture_patterns.get(&cap_name) {
                add_cap_regex(re_src);
            }
        } else if let Some((_, re_src)) = r.capture_patterns.iter().next() {
            add_cap_regex(re_src);
        }
    }
    for r in &machine.branch_routes {
        if let Some(cap_name) = extract_cap_name(r.key_expr.as_deref()) {
            if let Some(re_src) = r.capture_patterns.get(&cap_name) {
                add_cap_regex(re_src);
            }
        } else if let Some((_, re_src)) = r.capture_patterns.iter().next() {
            add_cap_regex(re_src);
        }
    }

    if let Some(sfa) = key_sfa {
        if sfa.accepts("ord-1") {
            return "ord-1".to_string();
        }
        if sfa.accepts("1") {
            return "1".to_string();
        }
        let mut avoid = ByteSet::range(0x00, 0x20);
        avoid.insert(b'/');
        avoid.insert(b'?');
        avoid.insert(b'#');
        if let Some(w) = sfa.shortest_witness_avoiding(avoid)
            && !w.is_empty()
        {
            return w;
        }
    }
    "ord-1".to_string()
}

fn materialize_route_path(
    path_template: &str,
    url_regex: Option<&str>,
    instance_key: &str,
) -> String {
    if let Some(re_src) = url_regex {
        return materialize_regex_path(re_src, instance_key);
    }
    materialize_path_template(path_template, instance_key)
}

fn materialize_regex_path(regex_src: &str, default_param: &str) -> String {
    let stripped = regex_src.strip_prefix('^').unwrap_or(regex_src);
    let stripped = stripped.strip_suffix('$').unwrap_or(stripped);

    let mut out = String::with_capacity(stripped.len());
    let chars: Vec<char> = stripped.chars().collect();
    let mut i = 0usize;
    while let Some(&ch) = chars.get(i) {
        if ch == '\\'
            && let Some(&next) = chars.get(i + 1)
        {
            out.push(next);
            i += 2;
            continue;
        }
        if ch == '(' {
            // Skip group `(?P<name>[^/]+)` or `(.*)` and emit a concrete segment
            let mut depth = 1usize;
            i += 1;
            while let Some(&c) = chars.get(i) {
                if c == '\\' {
                    i += 2;
                    continue;
                }
                if c == '(' {
                    depth += 1;
                } else if c == ')' {
                    depth -= 1;
                    if depth == 0 {
                        i += 1;
                        break;
                    }
                }
                i += 1;
            }
            out.push_str(default_param);
            continue;
        }
        out.push(ch);
        i += 1;
    }

    if out.is_empty() {
        "/".to_string()
    } else if out.starts_with('/') {
        out
    } else {
        format!("/{out}")
    }
}

fn materialize_path_template(template: &str, instance_key: &str) -> String {
    let mut segments = Vec::new();
    for seg in template.split('/') {
        if seg.starts_with(':') || seg == "*" {
            segments.push(instance_key);
        } else {
            segments.push(seg);
        }
    }
    let joined = segments.join("/");
    if joined.is_empty() {
        "/".to_string()
    } else if joined.starts_with('/') {
        joined
    } else {
        format!("/{joined}")
    }
}

// ============================================================================
// Zero-Config Built-In Machine & Timer Proofs (V030, V031, V032, V033, V035)
// ============================================================================

fn collect_explicit_terminals(model: &TefsmModel) -> FxHashMap<String, BTreeSet<String>> {
    let mut map: FxHashMap<String, BTreeSet<String>> = FxHashMap::default();
    for inv in &model.invariants {
        if inv.terminal.is_empty() {
            continue;
        }
        if let Some(m) = resolve_target_machine(model, inv) {
            let entry = map.entry(m.name.clone()).or_default();
            for t in &inv.terminal {
                entry.insert(t.to_string());
            }
        }
    }
    map
}

fn check_machine_guards(machine: &CompiledMachine, output: &mut TefsmOutput) {
    if machine.guards.is_empty() {
        return;
    }
    let mut all_ok = true;
    for (g_name, analysis) in &machine.guards {
        let affected_edges: Vec<String> = machine
            .states
            .iter()
            .flat_map(|st| {
                st.edges
                    .iter()
                    .filter(|e| e.guard.as_deref() == Some(g_name.as_str()))
                    .map(move |e| format!("{} --{}--> {}", st.name, e.event, e.target_name))
            })
            .collect();

        match &analysis.status {
            GuardStatus::Unsatisfiable { detail } => {
                all_ok = false;
                let expr_note = analysis
                    .expr_source
                    .as_deref()
                    .map_or_else(String::new, |e| format!(" (`{e}`)"));
                let edge_note = if affected_edges.is_empty() {
                    String::new()
                } else {
                    format!("; disables transitions: {}", affected_edges.join(", "))
                };
                output.findings.push(CheckFinding {
                    code: "V035".to_string(),
                    rule: "unsatisfiable-guard".to_string(),
                    category: CheckCategory::Machine,
                    severity: DiagnosticSeverity::Error,
                    verdict: FindingVerdict::Violated,
                    subject: format!("{}.{g_name}", machine.name),
                    message: format!(
                        "guard `{g_name}`{expr_note} on machine `{}` is unsatisfiable ({detail}){edge_note}",
                        machine.name
                    ),
                    location: None,
                    fix_hint: Some(format!(
                        "fix or relax guard `{g_name}` so at least one concrete request can satisfy it"
                    )),
                    counterexample: None,
                });
            }
            GuardStatus::Tautology(_) => {
                let expr_note = analysis
                    .expr_source
                    .as_deref()
                    .map_or_else(String::new, |e| format!(" (`{e}`)"));
                output.findings.push(CheckFinding {
                    code: "V036".to_string(),
                    rule: "tautological-guard".to_string(),
                    category: CheckCategory::Machine,
                    severity: DiagnosticSeverity::Info,
                    verdict: FindingVerdict::Violated,
                    subject: format!("{}.{g_name}", machine.name),
                    message: format!(
                        "guard `{g_name}`{expr_note} on machine `{}` is always true (tautology)",
                        machine.name
                    ),
                    location: None,
                    fix_hint: Some(format!(
                        "simplify or remove always-true guard `{g_name}` if unintentional"
                    )),
                    counterexample: None,
                });
            }
            GuardStatus::Satisfiable(_) => {
                output.proved_count += 1;
            }
            GuardStatus::Opaque { reason } => {
                all_ok = false;
                output.findings.push(CheckFinding {
                    code: "U035".to_string(),
                    rule: "opaque-guard".to_string(),
                    category: CheckCategory::Machine,
                    severity: DiagnosticSeverity::Info,
                    verdict: FindingVerdict::Unchecked,
                    subject: format!("{}.{g_name}", machine.name),
                    message: format!(
                        "guard `{g_name}` on machine `{}` could not be decided statically: {reason}",
                        machine.name
                    ),
                    location: None,
                    fix_hint: None,
                    counterexample: None,
                });
            }
        }
    }
    if all_ok {
        output.proved_count += 1;
    }
}

fn compute_reachability_ignoring_routes(machine: &CompiledMachine) -> BTreeSet<usize> {
    let mut visited = BTreeSet::new();
    if machine.states.is_empty() {
        return visited;
    }
    if !machine.is_drawn {
        for idx in 0..machine.states.len() {
            visited.insert(idx);
        }
        return visited;
    }
    let mut queue = VecDeque::new();
    visited.insert(machine.initial_state);
    queue.push_back(machine.initial_state);

    while let Some(u) = queue.pop_front() {
        let Some(st) = machine.states.get(u) else {
            continue;
        };
        for edge in &st.edges {
            let guard_unsat = edge.guard.as_ref().is_some_and(|g| {
                machine
                    .guards
                    .get(g)
                    .is_some_and(GuardAnalysis::is_unsatisfiable)
            });
            if !guard_unsat && visited.insert(edge.target) {
                queue.push_back(edge.target);
            }
        }
        for timer in st.active_timers() {
            if visited.insert(timer.target) {
                queue.push_back(timer.target);
            }
        }
    }
    visited
}

/// Compute the set of semantically reachable state indices from `machine.initial_state`.
#[must_use]
pub fn compute_semantic_reachability(machine: &CompiledMachine) -> BTreeSet<usize> {
    let mut visited = BTreeSet::new();
    if machine.states.is_empty() {
        return visited;
    }
    if !machine.is_drawn {
        // Monotone ordered machine: all states are reachable in forward order.
        for idx in 0..machine.states.len() {
            visited.insert(idx);
        }
        return visited;
    }

    let mut queue = VecDeque::new();
    visited.insert(machine.initial_state);
    queue.push_back(machine.initial_state);

    while let Some(u) = queue.pop_front() {
        let Some(st) = machine.states.get(u) else {
            continue;
        };
        for edge in &st.edges {
            if machine.is_edge_active(edge) && visited.insert(edge.target) {
                queue.push_back(edge.target);
            }
        }
        for timer in st.active_timers() {
            if visited.insert(timer.target) {
                queue.push_back(timer.target);
            }
        }
    }
    visited
}

fn check_semantic_unreachability(
    machine: &CompiledMachine,
    reachable: &BTreeSet<usize>,
    has_opaque_handlers: bool,
    output: &mut TefsmOutput,
) {
    if !machine.is_drawn || machine.states.is_empty() {
        return;
    }

    let reachable_with_opaque = if has_opaque_handlers {
        Some(compute_reachability_ignoring_routes(machine))
    } else {
        None
    };

    let mut any_unreachable = false;
    let mut any_unchecked = false;
    for st in &machine.states {
        if reachable.contains(&st.idx) {
            continue;
        }
        // If an opaque Rust/JS closure handler exists alongside this machine and could fire
        // unrouted events leading to `st`, emit Unchecked instead of a false V030!
        if let Some(ref opq_reach) = reachable_with_opaque
            && opq_reach.contains(&st.idx)
        {
            any_unchecked = true;
            output.findings.push(CheckFinding {
                code: "U030".to_string(),
                rule: "opaque-handler-machine-reachability".to_string(),
                category: CheckCategory::Machine,
                severity: DiagnosticSeverity::Info,
                verdict: FindingVerdict::Unchecked,
                subject: format!("{}.{}", machine.name, st.name),
                message: format!(
                    "reachability of `{}.{}` could not be proved/refuted because opaque handler mock(s) may fire unrouted events at runtime",
                    machine.name, st.name
                ),
                location: None,
                fix_hint: Some(
                    "Replace opaque closure handlers with declarative `fire:` mocks for exact static reachability proofs."
                        .to_string(),
                ),
                counterexample: None,
            });
            continue;
        }
        any_unreachable = true;

        // Diagnose root cause of unreachability
        let mut incoming_unsat_guards: Vec<String> = Vec::new();
        let mut incoming_unrouted_events: Vec<String> = Vec::new();
        let mut incoming_shadowed_timers: Vec<String> = Vec::new();
        let mut incoming_from_unreachable = false;

        for other in &machine.states {
            for e in &other.edges {
                if e.target == st.idx {
                    if let Some(ref g) = e.guard
                        && machine
                            .guards
                            .get(g)
                            .is_some_and(GuardAnalysis::is_unsatisfiable)
                    {
                        incoming_unsat_guards.push(g.clone());
                    } else if machine.has_fire_routes()
                        && machine.fire_route_for(&e.event).is_none()
                    {
                        incoming_unrouted_events.push(e.event.clone());
                    } else if !reachable.contains(&other.idx) {
                        incoming_from_unreachable = true;
                    }
                }
            }
            let min_d = other.min_timer_delay_ms();
            for t in &other.timers {
                if t.target == st.idx {
                    if Some(t.delay_ms) != min_d {
                        incoming_shadowed_timers
                            .push(format!("{}ms from `{}`", t.delay_ms, other.name));
                    } else if !reachable.contains(&other.idx) {
                        incoming_from_unreachable = true;
                    }
                }
            }
        }

        let cause = if !incoming_unsat_guards.is_empty() {
            incoming_unsat_guards.sort();
            incoming_unsat_guards.dedup();
            format!(
                "blocked by unsatisfiable guard(s): {}",
                incoming_unsat_guards.join(", ")
            )
        } else if !incoming_unrouted_events.is_empty() {
            incoming_unrouted_events.sort();
            incoming_unrouted_events.dedup();
            format!(
                "no active `fire:` route triggers event(s): {}",
                incoming_unrouted_events.join(", ")
            )
        } else if !incoming_shadowed_timers.is_empty() {
            format!(
                "only reachable via shadowed timer(s): {}",
                incoming_shadowed_timers.join(", ")
            )
        } else if incoming_from_unreachable {
            "part of a disconnected unreachable component/cycle".to_string()
        } else {
            "no incoming transition from any reachable state".to_string()
        };

        let init_name = machine
            .states
            .get(machine.initial_state)
            .map_or("initial", |s| s.name.as_str());

        output.findings.push(CheckFinding {
            code: "V030".to_string(),
            rule: "unreachable-state".to_string(),
            category: CheckCategory::Machine,
            severity: DiagnosticSeverity::Error,
            verdict: FindingVerdict::Violated,
            subject: format!("{}.{}", machine.name, st.name),
            message: format!(
                "state `{}.{}` is semantically unreachable from initial state `{init_name}` ({cause})",
                machine.name, st.name
            ),
            location: None,
            fix_hint: Some(format!(
                "add an active transition leading to `{}` or remove the dead state",
                st.name
            )),
            counterexample: None,
        });
    }

    if !any_unreachable && !any_unchecked {
        output.proved_count += 1;
    }
}

#[allow(clippy::too_many_arguments)]
fn check_non_terminal_deadlocks(
    model: &TefsmModel,
    machine: &CompiledMachine,
    reachable: &BTreeSet<usize>,
    explicit_terminals: Option<&BTreeSet<String>>,
    has_opaque_handlers: bool,
    config: &CheckConfig,
    registry: &MockRegistry,
    output: &mut TefsmOutput,
) {
    if !machine.is_drawn || machine.states.is_empty() {
        return;
    }

    // Warn if an explicit terminal list names a state that does not exist in the machine
    if let Some(terms) = explicit_terminals {
        for t_name in terms {
            if !machine.state_index.contains_key(t_name) {
                output.findings.push(CheckFinding {
                    code: "V031".to_string(),
                    rule: "unknown-terminal-state".to_string(),
                    category: CheckCategory::Invariant,
                    severity: DiagnosticSeverity::Warning,
                    verdict: FindingVerdict::Violated,
                    subject: format!("{}.{t_name}", machine.name),
                    message: format!(
                        "declared terminal state `{t_name}` does not exist in machine `{}`",
                        machine.name
                    ),
                    location: None,
                    fix_hint: Some("check spelling of state names under `terminal:`".to_string()),
                    counterexample: None,
                });
            }
        }
    }

    let mut any_deadlock = false;
    let mut any_unchecked = false;
    for &idx in reachable {
        let Some(st) = machine.states.get(idx) else {
            continue;
        };
        let has_enabled_edge = st.edges.iter().any(|e| machine.is_edge_active(e));
        let has_enabled_timer = st.active_timers().next().is_some();
        if has_enabled_edge || has_enabled_timer {
            continue;
        }

        // State `st` has zero enabled outgoing transitions!
        let is_deadlock_violation = if let Some(terms) = explicit_terminals {
            !terms.contains(&st.name)
        } else {
            // Zero-config mode: provably a non-terminal deadlock if:
            // (a) outgoing edges were declared on this state, all blocked (unsat guard / unrouted), OR
            // (b) initial state cannot take any transition at all.
            !st.edges.is_empty() || idx == machine.initial_state
        };

        if !is_deadlock_violation {
            continue;
        }

        // If opaque handler mocks exist alongside this machine and `st` has a declared outgoing
        // edge whose guard is NOT unsatisfiable, an opaque handler could fire that event!
        if has_opaque_handlers
            && st.edges.iter().any(|e| {
                !e.guard.as_ref().is_some_and(|g| {
                    machine
                        .guards
                        .get(g)
                        .is_some_and(GuardAnalysis::is_unsatisfiable)
                })
            })
        {
            any_unchecked = true;
            output.findings.push(CheckFinding {
                code: "U030".to_string(),
                rule: "opaque-handler-machine-deadlock".to_string(),
                category: CheckCategory::Machine,
                severity: DiagnosticSeverity::Info,
                verdict: FindingVerdict::Unchecked,
                subject: format!("{}.{}", machine.name, st.name),
                message: format!(
                    "deadlock check on `{}.{}` is unchecked because opaque handler mock(s) may fire unrouted outgoing events at runtime",
                    machine.name, st.name
                ),
                location: None,
                fix_hint: Some(
                    "Replace opaque closure handlers with declarative `fire:` mocks for exact deadlock proofs."
                        .to_string(),
                ),
                counterexample: None,
            });
            continue;
        }

        any_deadlock = true;
        let reason = if explicit_terminals.is_some() {
            "not listed in declared `terminal:` states and has no enabled outgoing transitions"
        } else if !st.edges.is_empty() {
            "all declared outgoing edges are disabled (unsatisfiable guard or missing `fire:` route)"
        } else {
            "initial state has no enabled outgoing event or `after:` timer"
        };

        let ce = shortest_trace_to_state(
            model,
            machine,
            idx,
            config,
            registry,
            format!(
                "deadlock reached at non-terminal state `{}.{}`",
                machine.name, st.name
            ),
            format!(
                "state `{}` should have at least one enabled outgoing transition",
                st.name
            ),
        );

        output.findings.push(CheckFinding {
            code: "V031".to_string(),
            rule: "non-terminal-deadlock".to_string(),
            category: if explicit_terminals.is_some() {
                CheckCategory::Invariant
            } else {
                CheckCategory::Machine
            },
            severity: DiagnosticSeverity::Error,
            verdict: FindingVerdict::Violated,
            subject: format!("{}.{}", machine.name, st.name),
            message: format!(
                "non-terminal deadlock at `{}.{}`: {reason}",
                machine.name, st.name
            ),
            location: None,
            fix_hint: Some(format!(
                "add an outgoing event/`after:` timer from `{}` or declare `{}` under `terminal:`",
                st.name, st.name
            )),
            counterexample: ce,
        });
    }

    if !any_deadlock && !any_unchecked && (explicit_terminals.is_some() || machine.is_drawn) {
        output.proved_count += 1;
    }
}

fn check_timer_anomalies(
    model: &TefsmModel,
    machine: &CompiledMachine,
    reachable: &BTreeSet<usize>,
    config: &CheckConfig,
    registry: &MockRegistry,
    output: &mut TefsmOutput,
) {
    let mut has_any_timer = false;
    let mut any_anomaly = false;

    // 1. Shadowed `after:` timers (`d_2 > d_min`)
    for st in &machine.states {
        if st.timers.is_empty() {
            continue;
        }
        has_any_timer = true;
        if st.timers.len() >= 2
            && let Some(min_timer) = st.timers.iter().min_by_key(|t| t.delay_ms)
        {
            for timer in &st.timers {
                if timer.delay_ms > min_timer.delay_ms {
                    any_anomaly = true;
                    output.findings.push(CheckFinding {
                        code: "V032".to_string(),
                        rule: "shadowed-timer".to_string(),
                        category: CheckCategory::Machine,
                        severity: DiagnosticSeverity::Warning,
                        verdict: FindingVerdict::Violated,
                        subject: format!("{}.{}", machine.name, st.name),
                        message: format!(
                            "shadowed `after:` timer on `{}.{}`: `{}ms -> {}` can never fire because earlier timer `{}ms -> {}` always fires first",
                            machine.name,
                            st.name,
                            timer.delay_ms,
                            timer.target_name,
                            min_timer.delay_ms,
                            min_timer.target_name
                        ),
                        location: None,
                        fix_hint: Some(format!(
                            "remove the dead {}ms timer or split into distinct states",
                            timer.delay_ms
                        )),
                        counterexample: None,
                    });
                }
            }
        }
    }

    // 2. Timer-only cycles & zero-duration Zeno timer loops (via iterative Tarjan SCC)
    let n = machine.states.len();
    let mut timer_adj: Vec<Vec<(usize, u64)>> = vec![Vec::new(); n];
    for st in &machine.states {
        if let Some(adj) = timer_adj.get_mut(st.idx) {
            for t in st.active_timers() {
                adj.push((t.target, t.delay_ms));
            }
        }
    }

    let simple_adj: Vec<Vec<usize>> = timer_adj
        .iter()
        .map(|edges| edges.iter().map(|&(to, _)| to).collect())
        .collect();
    let sccs = tarjan_sccs(&simple_adj);

    for mut scc in sccs {
        scc.sort_unstable();
        let is_cycle = if scc.len() >= 2 {
            true
        } else if let Some(&only) = scc.first() {
            simple_adj
                .get(only)
                .is_some_and(|nbrs| nbrs.contains(&only))
        } else {
            false
        };
        if !is_cycle {
            continue;
        }

        // Only report if at least one state in the cycle is reachable (or report all with note)
        let entry = scc
            .iter()
            .copied()
            .find(|idx| reachable.contains(idx))
            .or_else(|| scc.first().copied());
        let Some(entry_idx) = entry else {
            continue;
        };
        any_anomaly = true;

        let scc_set: FxHashSet<usize> = scc.iter().copied().collect();
        let is_zeno = is_zero_duration_cycle(&timer_adj, &scc_set);
        let cycle_names: Vec<&str> = scc
            .iter()
            .filter_map(|&idx| machine.states.get(idx).map(|s| s.name.as_str()))
            .collect();
        let entry_name = machine
            .states
            .get(entry_idx)
            .map_or("unknown", |s| s.name.as_str());

        let ce = build_timer_cycle_lasso(
            model, machine, entry_idx, &scc_set, &timer_adj, config, registry,
        );

        let kind_desc = if is_zeno {
            "zero-duration Zeno timer loop"
        } else {
            "autonomous timer-only cycle (hits runtime CHAIN = 32 cap on clock advance)"
        };

        output.findings.push(CheckFinding {
            code: "V032".to_string(),
            rule: if is_zeno {
                "timer-zeno-loop".to_string()
            } else {
                "timer-cycle".to_string()
            },
            category: CheckCategory::Machine,
            severity: DiagnosticSeverity::Error,
            verdict: FindingVerdict::Violated,
            subject: format!("{}.{entry_name}", machine.name),
            message: format!(
                "{kind_desc} detected in machine `{}` across states [{}]",
                machine.name,
                cycle_names.join(" -> ")
            ),
            location: None,
            fix_hint: Some(
                "break the autonomous `after:` cycle with an explicit terminal state or event-gated transition"
                    .to_string(),
            ),
            counterexample: ce,
        });
    }

    if has_any_timer && !any_anomaly {
        output.proved_count += 1;
    }
}

fn is_zero_duration_cycle(timer_adj: &[Vec<(usize, u64)>], scc_set: &FxHashSet<usize>) -> bool {
    let mut zero_adj: FxHashMap<usize, Vec<usize>> = FxHashMap::default();
    for &u in scc_set {
        if let Some(edges) = timer_adj.get(u) {
            for &(v, d) in edges {
                if d == 0 && scc_set.contains(&v) {
                    zero_adj.entry(u).or_default().push(v);
                }
            }
        }
    }
    // Check if there is any directed cycle in `zero_adj`
    for &start in zero_adj.keys() {
        let mut stack = vec![start];
        let mut seen = FxHashSet::default();
        while let Some(u) = stack.pop() {
            if let Some(nbrs) = zero_adj.get(&u) {
                for &v in nbrs {
                    if v == start {
                        return true;
                    }
                    if seen.insert(v) {
                        stack.push(v);
                    }
                }
            }
        }
    }
    false
}

fn check_missing_state_handlers(
    model: &TefsmModel,
    config: &CheckConfig,
    registry: &MockRegistry,
    output: &mut TefsmOutput,
) {
    for machine in &model.machines {
        if machine.branch_routes.is_empty() {
            continue;
        }
        let reachable = compute_semantic_reachability(machine);
        for route in &machine.branch_routes {
            if route.has_wildcard_else {
                output.proved_count += 1;
                continue;
            }
            let mut missing = Vec::new();
            for &idx in &reachable {
                if let Some(st) = machine.states.get(idx)
                    && !route.covered_states.contains(&st.name)
                {
                    missing.push(st);
                }
            }
            if missing.is_empty() {
                output.proved_count += 1;
                continue;
            }
            for st in missing {
                let mut ce = shortest_trace_to_state(
                    model,
                    machine,
                    st.idx,
                    config,
                    registry,
                    format!(
                        "mock `{}` returns 501 for reachable state `{}.{}`",
                        route.mock_id, machine.name, st.name
                    ),
                    format!("route `{}` handles state `{}`", route.mock_id, st.name),
                );
                if let Some(ref mut counterexample) = ce {
                    let instance_key = synthesize_instance_key_for_machine(machine);
                    let req = ConcreteRequest::new(
                        route.method.clone(),
                        materialize_route_path(
                            &route.path_template,
                            route.url_regex.as_deref(),
                            &instance_key,
                        ),
                    );
                    counterexample.steps.push(TraceStep {
                        request: req,
                        advance_clock_ms: None,
                        expected_note: Some(format!(
                            "handled response for state `{}.{}`",
                            machine.name, st.name
                        )),
                        actual_note: Some(format!(
                            "HTTP 501: mock `{}` has no `states:` arm for `{}`",
                            route.mock_id, st.name
                        )),
                    });
                    counterexample.timeline_ascii =
                        Some(render_ascii_timeline(&counterexample.steps, None));
                }

                output.findings.push(CheckFinding {
                    code: "V033".to_string(),
                    rule: "missing-state-handler".to_string(),
                    category: CheckCategory::Machine,
                    severity: DiagnosticSeverity::Error,
                    verdict: FindingVerdict::Violated,
                    subject: format!("{}:{}.{}", route.mock_id, machine.name, st.name),
                    message: format!(
                        "mock `{}` branches on machine `{}` via `when:`/`states:` but has no handler arm for reachable state `{}` (runtime returns 501)",
                        route.mock_id, machine.name, st.name
                    ),
                    location: None,
                    fix_hint: Some(format!(
                        "add a `{}:` response arm under `states:` on mock `{}`",
                        st.name, route.mock_id
                    )),
                    counterexample: ce,
                });
            }
        }
    }
}

// ============================================================================
// Scalarset Canonical Symmetry Reduction & POR State-Space Engine
// ============================================================================

/// Local state of a single machine instance in a multi-instance TEFSM product.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct InstanceLocalState {
    pub state_idx: u16,
    /// Active-clock normalized elapsed milliseconds (0 whenever current state has no timer).
    pub timer_elapsed_ms: u64,
    /// Per-instance monitor flags (e.g. Past-LTL history bits).
    pub monitor_bits: u16,
}

/// Canonical multi-instance product state under Scalarset Symmetry Reduction.
///
/// Each machine's `k` interchangeable instances are sorted lexicographically so all
/// $k!$ key permutations collapse to a single canonical representative and 128-bit
/// fingerprint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScalarsetState {
    /// Per-machine sorted vector of instance local states.
    pub machines: Vec<Vec<InstanceLocalState>>,
    /// Global monitor flags (for cross-instance or global properties).
    pub global_flags: u64,
}

impl ScalarsetState {
    /// Build an initial canonical state with `instances_per_machine` copies of each machine.
    #[must_use]
    pub fn initial(model: &TefsmModel, instances_per_machine: usize) -> Self {
        let k = instances_per_machine.max(1);
        let machines = model
            .machines
            .iter()
            .map(|m| {
                let init_idx = u16::try_from(m.initial_state).unwrap_or(0);
                vec![
                    InstanceLocalState {
                        state_idx: init_idx,
                        timer_elapsed_ms: 0,
                        monitor_bits: 0,
                    };
                    k
                ]
            })
            .collect();
        Self {
            machines,
            global_flags: 0,
        }
    }

    /// Canonicalize all per-machine instance tuples by lexicographical sort.
    pub fn canonicalize(&mut self) {
        for instances in &mut self.machines {
            instances.sort_unstable();
        }
    }

    /// Return a canonicalized clone of this state.
    #[must_use]
    pub fn canonicalized(&self) -> Self {
        let mut cloned = self.clone();
        cloned.canonicalize();
        cloned
    }

    /// Compute a collision-resistant 128-bit fingerprint of the canonical state.
    #[must_use]
    pub fn fingerprint_128(&self) -> u128 {
        let mut h1 = FxHasher::default();
        self.global_flags.hash(&mut h1);
        for instances in &self.machines {
            instances.len().hash(&mut h1);
            for inst in instances {
                inst.hash(&mut h1);
            }
        }
        let lo = h1.finish();

        // Independent FNV-1a 64-bit hash with domain separation for high 64 bits
        let mut hi: u64 = 0xcbf2_9ce4_8422_2325;
        let mix = |acc: &mut u64, v: u64| {
            *acc ^= v;
            *acc = acc.wrapping_mul(0x0100_0000_01b3);
        };
        mix(&mut hi, self.global_flags ^ 0x9e37_79b9_7f4a_7c15);
        for (m_idx, instances) in self.machines.iter().enumerate() {
            mix(&mut hi, u64::try_from(m_idx).unwrap_or(0));
            mix(&mut hi, u64::try_from(instances.len()).unwrap_or(0));
            for inst in instances {
                mix(&mut hi, u64::from(inst.state_idx));
                mix(&mut hi, inst.timer_elapsed_ms);
                mix(&mut hi, u64::from(inst.monitor_bits));
            }
        }

        (u128::from(hi) << 64) | u128::from(lo)
    }
}

/// Summary statistics from scalarset symmetry-reduced multi-instance exploration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScalarsetExplorationStats {
    /// Distinct canonical states explored after scalarset symmetry + POR reduction.
    pub canonical_states: usize,
    /// Number of transitions expanded.
    pub transitions_explored: usize,
    /// Maximum BFS depth reached.
    pub max_depth_reached: usize,
    /// `true` if exploration stopped early due to `max_states` or `max_depth`.
    pub truncated: bool,
}

/// Explore the reachable multi-instance state space of `model`.
///
/// Applies Scalarset Canonical Symmetry Reduction and Static Partial-Order Reduction
/// (deduplicating identical local instance representatives and skipping redundant
/// commuting interleavings).
#[must_use]
pub fn explore_scalarset_state_space(
    model: &TefsmModel,
    instances_per_machine: usize,
    config: &CheckConfig,
) -> ScalarsetExplorationStats {
    let init = ScalarsetState::initial(model, instances_per_machine).canonicalized();
    let mut visited: FxHashSet<u128> = FxHashSet::default();
    let mut queue: VecDeque<(ScalarsetState, usize)> = VecDeque::new();

    visited.insert(init.fingerprint_128());
    queue.push_back((init, 0));

    let mut transitions_explored = 0usize;
    let mut max_depth_reached = 0usize;
    let mut truncated = false;

    while let Some((curr, depth)) = queue.pop_front() {
        max_depth_reached = max_depth_reached.max(depth);
        if depth >= config.max_depth {
            truncated = true;
            continue;
        }

        // 1. Per-machine event transitions with Symmetry + POR deduplication
        for (m_idx, machine) in model.machines.iter().enumerate() {
            let Some(instances) = curr.machines.get(m_idx) else {
                continue;
            };
            // Static POR / symmetry: identical local instance states are interchangeable,
            // so expand each unique local state at most once!
            let mut seen_local: FxHashSet<InstanceLocalState> = FxHashSet::default();
            for (inst_idx, &inst) in instances.iter().enumerate() {
                if !seen_local.insert(inst) {
                    continue;
                }
                let s_idx = usize::from(inst.state_idx);
                let Some(st) = machine.states.get(s_idx) else {
                    continue;
                };
                for edge in &st.edges {
                    if !machine.is_edge_active(edge) {
                        continue;
                    }
                    transitions_explored += 1;
                    let mut next = curr.clone();
                    if let Some(m_insts) = next.machines.get_mut(m_idx)
                        && let Some(slot) = m_insts.get_mut(inst_idx)
                    {
                        slot.state_idx = u16::try_from(edge.target).unwrap_or(0);
                        slot.timer_elapsed_ms = 0;
                    }
                    next.canonicalize();
                    let fp = next.fingerprint_128();
                    if visited.insert(fp) {
                        if visited.len() >= config.max_states {
                            truncated = true;
                            return ScalarsetExplorationStats {
                                canonical_states: visited.len(),
                                transitions_explored,
                                max_depth_reached,
                                truncated,
                            };
                        }
                        queue.push_back((next, depth + 1));
                    }
                }
            }
        }

        // 2. Next-event clock-jump abstraction across all timed instances
        if let Some(delta_ms) = next_clock_jump_delta(model, &curr) {
            transitions_explored += 1;
            let next = apply_clock_jump(model, &curr, delta_ms).canonicalized();
            let fp = next.fingerprint_128();
            if visited.insert(fp) {
                if visited.len() >= config.max_states {
                    truncated = true;
                    return ScalarsetExplorationStats {
                        canonical_states: visited.len(),
                        transitions_explored,
                        max_depth_reached,
                        truncated,
                    };
                }
                queue.push_back((next, depth + 1));
            }
        }
    }

    ScalarsetExplorationStats {
        canonical_states: visited.len(),
        transitions_explored,
        max_depth_reached,
        truncated,
    }
}

fn next_clock_jump_delta(model: &TefsmModel, state: &ScalarsetState) -> Option<u64> {
    let mut min_rem: Option<u64> = None;
    for (m_idx, machine) in model.machines.iter().enumerate() {
        let Some(instances) = state.machines.get(m_idx) else {
            continue;
        };
        for inst in instances {
            let Some(st) = machine.states.get(usize::from(inst.state_idx)) else {
                continue;
            };
            if let Some(min_d) = st.min_timer_delay_ms() {
                let rem = min_d.saturating_sub(inst.timer_elapsed_ms);
                min_rem = Some(min_rem.map_or(rem, |cur| cur.min(rem)));
            }
        }
    }
    min_rem
}

fn apply_clock_jump(model: &TefsmModel, state: &ScalarsetState, delta_ms: u64) -> ScalarsetState {
    let mut next = state.clone();
    for (m_idx, machine) in model.machines.iter().enumerate() {
        let Some(instances) = next.machines.get_mut(m_idx) else {
            continue;
        };
        for inst in instances {
            let Some(st) = machine.states.get(usize::from(inst.state_idx)) else {
                continue;
            };
            let Some(min_d) = st.min_timer_delay_ms() else {
                inst.timer_elapsed_ms = 0;
                continue;
            };
            let advanced = inst.timer_elapsed_ms.saturating_add(delta_ms);
            if advanced >= min_d {
                if let Some(timer) = st.active_timers().next() {
                    inst.state_idx = u16::try_from(timer.target).unwrap_or(0);
                    inst.timer_elapsed_ms = 0;
                }
            } else {
                inst.timer_elapsed_ms = advanced;
            }
        }
    }
    next
}

// ============================================================================
// Plain-English `invariants:` Compiler & Temporal Model Checking
// ============================================================================

#[derive(Debug, Clone)]
enum StepAction {
    Event {
        from_idx: usize,
        to_idx: usize,
        event: String,
        guard: Option<String>,
        from_global: bool,
        witness: Option<GuardWitnesses>,
        /// Optional simulated pre-event idle wait in ms (up to `d_min - 1` before firing an event).
        wait_before_ms: Option<u64>,
    },
    Timer {
        from_idx: usize,
        to_idx: usize,
        delay_ms: u64,
    },
    DeadlineExpired {
        at_idx: usize,
        waited_ms: u64,
        limit_ms: u64,
    },
}

#[derive(Debug, Clone)]
enum StateOrEventMatcher {
    StateIdx(usize),
    EventName(String),
    Expr(GuardExpr),
}

impl StateOrEventMatcher {
    fn parse(machine: &CompiledMachine, raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim();
        if let Some(&idx) = machine.state_index.get(trimmed) {
            return Ok(Self::StateIdx(idx));
        }
        // Check if it matches any event name on this machine
        let is_event = machine
            .states
            .iter()
            .any(|s| s.edges.iter().any(|e| e.event == trimmed));
        if is_event {
            return Ok(Self::EventName(trimmed.to_string()));
        }
        // Otherwise parse as a Tera predicate expression
        parse_guard_expr(trimmed).map(Self::Expr)
    }

    fn matches_state(
        &self,
        machine: &CompiledMachine,
        state_idx: usize,
        edge_guard: Option<&GuardExpr>,
    ) -> Option<GuardWitnesses> {
        match self {
            Self::StateIdx(target) => {
                if *target == state_idx {
                    Some(GuardWitnesses::default())
                } else {
                    None
                }
            }
            Self::EventName(_) => None,
            Self::Expr(expr) => {
                let st = machine.states.get(state_idx)?;
                let all_states = machine.state_names();
                predicate_satisfiable_in_state(expr, &st.name, &all_states, edge_guard)
            }
        }
    }

    fn matches_event(&self, event: &str) -> bool {
        matches!(self, Self::EventName(name) if name == event)
    }
}

fn resolve_target_machine<'a>(
    model: &'a TefsmModel,
    inv: &InvariantConfig,
) -> Option<&'a CompiledMachine> {
    if let Some(ref m_name) = inv.machine {
        return model.machine(m_name.as_str());
    }
    if inv.mcp || inv.on.is_some() {
        return None;
    }
    if model.machines.len() == 1 {
        return model.machines.first();
    }
    // Infer unique machine matching state names mentioned in precedes / eventually / terminal
    let mut mentioned_states: Vec<&str> = Vec::new();
    for t in &inv.terminal {
        mentioned_states.push(t.as_str());
    }
    if let Some(ref p) = inv.precedes {
        mentioned_states.push(p.before.as_str());
        mentioned_states.push(p.target.as_str());
    }
    if let Some(ref e) = inv.eventually {
        mentioned_states.push(e.trigger.as_str());
        mentioned_states.push(e.target.as_str());
    }
    if mentioned_states.is_empty() {
        return None;
    }
    let candidates: Vec<&CompiledMachine> = model
        .machines
        .iter()
        .filter(|m| {
            mentioned_states
                .iter()
                .all(|s| m.state_index.contains_key(*s))
        })
        .collect();
    if candidates.len() == 1 {
        candidates.first().copied()
    } else {
        None
    }
}

fn invariant_severity(inv: &InvariantConfig) -> DiagnosticSeverity {
    match inv.severity {
        InvariantSeverity::Error => DiagnosticSeverity::Error,
        InvariantSeverity::Warning => DiagnosticSeverity::Warning,
    }
}

fn check_invariant(
    model: &TefsmModel,
    inv: &InvariantConfig,
    config: &CheckConfig,
    registry: &MockRegistry,
    output: &mut TefsmOutput,
) {
    // Route (`on:`) and MCP (`mcp: true`) invariants require live/trace verification (`--trace`),
    // never silently drop them in static single-machine TEFSM mode!
    if inv.on.is_some() || inv.mcp {
        let kind = if inv.mcp && inv.on.is_some() {
            "`mcp: true` and `on:`"
        } else if inv.mcp {
            "`mcp: true`"
        } else {
            "`on:` route"
        };
        output.findings.push(CheckFinding {
            code: "U030".to_string(),
            rule: "trace-only-invariant".to_string(),
            category: CheckCategory::Invariant,
            severity: DiagnosticSeverity::Info,
            verdict: FindingVerdict::Unchecked,
            subject: inv.id.to_string(),
            message: format!(
                "invariant `{}` uses {kind} targeting which is verified in `--trace` mode rather than static TEFSM model checking",
                inv.id
            ),
            location: None,
            fix_hint: Some("Run `ferrimock verify --trace <har-or-jsonl>` to check route/MCP invariants.".to_string()),
            counterexample: None,
        });
        return;
    }

    // Non-default `scope:` tracking is verified in `--trace` mode, not single-instance TEFSM!
    if !inv.scope.is_default() {
        output.findings.push(CheckFinding {
            code: "U030".to_string(),
            rule: "scoped-invariant-unchecked".to_string(),
            category: CheckCategory::Invariant,
            severity: DiagnosticSeverity::Info,
            verdict: FindingVerdict::Unchecked,
            subject: inv.id.to_string(),
            message: format!(
                "invariant `{}` specifies custom `scope:` ({:?}) which is verified in `--trace` mode rather than single-machine TEFSM model checking",
                inv.id, inv.scope
            ),
            location: None,
            fix_hint: Some("Run `ferrimock verify --trace <har-or-jsonl>` to verify multi-key scoped invariants.".to_string()),
            counterexample: None,
        });
        return;
    }

    // When `machine:` is omitted and `>= 2` machines are registered, emit Unchecked instead of silently dropping!
    if inv.machine.is_none() && model.machines.len() >= 2 {
        output.findings.push(CheckFinding {
            code: "U030".to_string(),
            rule: "ambiguous-invariant-machine".to_string(),
            category: CheckCategory::Invariant,
            severity: DiagnosticSeverity::Info,
            verdict: FindingVerdict::Unchecked,
            subject: inv.id.to_string(),
            message: format!(
                "invariant `{}` omits `machine:` while {} machines are registered; cannot uniquely bind in static single-machine TEFSM mode",
                inv.id,
                model.machines.len()
            ),
            location: None,
            fix_hint: Some("Set `machine: <name>` explicitly on the invariant or verify with `--trace`.".to_string()),
            counterexample: None,
        });
        return;
    }

    let Some(machine) = resolve_target_machine(model, inv) else {
        if let Some(ref m_name) = inv.machine {
            output.findings.push(CheckFinding {
                code: "U034".to_string(),
                rule: "unknown-invariant-machine".to_string(),
                category: CheckCategory::Invariant,
                severity: DiagnosticSeverity::Warning,
                verdict: FindingVerdict::Unchecked,
                subject: inv.id.to_string(),
                message: format!(
                    "invariant `{}` references undeclared machine `{m_name}`",
                    inv.id
                ),
                location: None,
                fix_hint: Some(format!("declare machine `{m_name}` under `machines:`")),
                counterexample: None,
            });
        } else {
            output.findings.push(CheckFinding {
                code: "U030".to_string(),
                rule: "unchecked-invariant".to_string(),
                category: CheckCategory::Invariant,
                severity: DiagnosticSeverity::Info,
                verdict: FindingVerdict::Unchecked,
                subject: inv.id.to_string(),
                message: format!(
                    "invariant `{}` has no target machine registered in static TEFSM mode (verified in `--trace` mode)",
                    inv.id
                ),
                location: None,
                fix_hint: Some("Declare a target `machine:` or verify in `--trace` mode.".to_string()),
                counterexample: None,
            });
        }
        return;
    };

    // 1. `never:` (plain or Past-LTL `<forbidden> after <anchor>`)
    if let Some(ref never_raw) = inv.never {
        check_never_invariant(
            model,
            machine,
            inv,
            never_raw.as_str(),
            config,
            registry,
            output,
        );
    }

    // 2. `always:`
    if let Some(ref always_raw) = inv.always {
        check_always_invariant(
            model,
            machine,
            inv,
            always_raw.as_str(),
            config,
            registry,
            output,
        );
    }

    // 3. `precedes:`
    if let Some(ref precedes) = inv.precedes {
        check_precedes_invariant(model, machine, inv, precedes, config, registry, output);
    }

    // 4. `eventually:` (unbounded liveness or bounded `within:` response)
    if let Some(ref eventually) = inv.eventually {
        check_eventually_invariant(model, machine, inv, eventually, config, registry, output);
    }

    // 5. `after:` + `forbid_until:` temporal cool-down
    if let (Some(anchor), Some(forbid)) = (&inv.after, &inv.forbid_until) {
        check_forbid_until_invariant(
            model,
            machine,
            inv,
            anchor.as_str(),
            forbid,
            config,
            registry,
            output,
        );
    }
}

/// Split `<forbidden> after <anchor>` outside quoted strings (case-insensitive `after`).
fn split_past_ltl_after(expr: &str) -> Option<(&str, &str)> {
    let chars: Vec<(usize, char)> = expr.char_indices().collect();
    let mut in_quote: Option<char> = None;
    let mut depth = 0usize;

    let mut i = 0usize;
    while let Some(&(byte_pos, ch)) = chars.get(i) {
        if let Some(q) = in_quote {
            if ch == '\\' {
                i += 2;
                continue;
            }
            if ch == q {
                in_quote = None;
            }
            i += 1;
            continue;
        }
        match ch {
            '\'' | '"' => in_quote = Some(ch),
            '(' => depth += 1,
            ')' => depth = depth.saturating_sub(1),
            _ if depth == 0 => {
                if let Some(slice) = expr.get(byte_pos..)
                    && slice.len() >= 5
                    && slice
                        .get(..5)
                        .is_some_and(|w| w.eq_ignore_ascii_case("after"))
                {
                    let before_ok = byte_pos == 0
                        || expr
                            .get(..byte_pos)
                            .and_then(|s| s.chars().last())
                            .is_some_and(char::is_whitespace);
                    let after_ok = slice
                        .get(5..)
                        .and_then(|s| s.chars().next())
                        .is_some_and(char::is_whitespace);
                    if before_ok && after_ok {
                        let lhs = expr.get(..byte_pos)?.trim();
                        let rhs = slice.get(5..)?.trim();
                        if !lhs.is_empty() && !rhs.is_empty() {
                            return Some((lhs, rhs));
                        }
                    }
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

// --- Safety Explorer (BFS with Guaranteed Minimal-Length Counterexample) ---

struct BfsNode {
    state_idx: usize,
    monitor: u64,
    parent: Option<usize>,
    action: Option<StepAction>,
    depth: usize,
}

enum SafetyOutcome {
    Proved,
    Violated(Vec<StepAction>),
    BoundedOk {
        depth: usize,
        states_explored: usize,
    },
}

fn run_bfs_safety<InitF, CheckF, StepF>(
    machine: &CompiledMachine,
    config: &CheckConfig,
    init_monitor: InitF,
    is_violated: CheckF,
    next_monitor: StepF,
) -> SafetyOutcome
where
    InitF: Fn(usize) -> (u64, bool),
    CheckF: Fn(usize, u64, Option<&StepAction>) -> Option<Option<GuardWitnesses>>,
    StepF: Fn(usize, u64, &StepAction) -> u64,
{
    if machine.states.is_empty() {
        return SafetyOutcome::Proved;
    }

    let (init_mon, init_bad) = init_monitor(machine.initial_state);
    if init_bad {
        return SafetyOutcome::Violated(Vec::new());
    }

    let mut nodes: Vec<BfsNode> = Vec::new();
    let mut visited: FxHashSet<(usize, u64)> = FxHashSet::default();
    let mut queue: VecDeque<usize> = VecDeque::new();

    nodes.push(BfsNode {
        state_idx: machine.initial_state,
        monitor: init_mon,
        parent: None,
        action: None,
        depth: 0,
    });
    visited.insert((machine.initial_state, init_mon));
    queue.push_back(0);

    let mut budget_hit = false;
    let mut max_depth_seen = 0usize;

    while let Some(node_idx) = queue.pop_front() {
        let Some(node) = nodes.get(node_idx) else {
            continue;
        };
        let curr_state = node.state_idx;
        let curr_mon = node.monitor;
        let curr_depth = node.depth;
        max_depth_seen = max_depth_seen.max(curr_depth);

        if curr_depth >= config.max_depth {
            budget_hit = true;
            continue;
        }

        let transitions = active_transitions_from(machine, curr_state);
        for mut action in transitions {
            let to_idx = action_target(&action);
            if let Some(extra_witness) = is_violated(to_idx, curr_mon, Some(&action)) {
                if let (StepAction::Event { witness, .. }, Some(extra)) =
                    (&mut action, extra_witness)
                {
                    merge_witnesses(witness, extra);
                }
                let mut trace = reconstruct_trace(&nodes, node_idx);
                trace.push(action);
                return SafetyOutcome::Violated(trace);
            }

            let new_mon = next_monitor(to_idx, curr_mon, &action);
            if visited.insert((to_idx, new_mon)) {
                if visited.len() > config.max_states {
                    budget_hit = true;
                    continue;
                }
                let next_node_idx = nodes.len();
                nodes.push(BfsNode {
                    state_idx: to_idx,
                    monitor: new_mon,
                    parent: Some(node_idx),
                    action: Some(action),
                    depth: curr_depth + 1,
                });
                queue.push_back(next_node_idx);
            }
        }
    }

    if budget_hit {
        SafetyOutcome::BoundedOk {
            depth: max_depth_seen,
            states_explored: visited.len(),
        }
    } else {
        SafetyOutcome::Proved
    }
}

fn active_transitions_from(machine: &CompiledMachine, state_idx: usize) -> Vec<StepAction> {
    let mut actions = Vec::new();
    let Some(st) = machine.states.get(state_idx) else {
        return actions;
    };

    if !machine.is_drawn {
        // Monotone ordered machine: implicit forward moves to later states
        for target in (state_idx + 1)..machine.states.len() {
            if let Some(t_st) = machine.states.get(target) {
                actions.push(StepAction::Event {
                    from_idx: state_idx,
                    to_idx: target,
                    event: format!("advance_to_{}", t_st.name),
                    guard: None,
                    from_global: false,
                    witness: None,
                    wait_before_ms: None,
                });
            }
        }
        return actions;
    }

    for edge in &st.edges {
        if !machine.is_edge_active(edge) {
            continue;
        }
        let witness = edge
            .guard
            .as_deref()
            .and_then(|g| machine.guards.get(g))
            .and_then(GuardAnalysis::witness)
            .cloned();
        actions.push(StepAction::Event {
            from_idx: state_idx,
            to_idx: edge.target,
            event: edge.event.clone(),
            guard: edge.guard.clone(),
            from_global: edge.from_global,
            witness,
            wait_before_ms: None,
        });
    }

    for timer in st.active_timers() {
        actions.push(StepAction::Timer {
            from_idx: state_idx,
            to_idx: timer.target,
            delay_ms: timer.delay_ms,
        });
    }

    actions
}

fn action_target(action: &StepAction) -> usize {
    match action {
        StepAction::Event { to_idx, .. } | StepAction::Timer { to_idx, .. } => *to_idx,
        StepAction::DeadlineExpired { at_idx, .. } => *at_idx,
    }
}

fn merge_witnesses(slot: &mut Option<GuardWitnesses>, extra: GuardWitnesses) {
    if extra.assignments.is_empty() {
        return;
    }
    if let Some(existing) = slot {
        for (k, v) in extra.assignments {
            if !k.is_state() {
                existing.assignments.insert(k, v);
            }
        }
    } else {
        let filtered: BTreeMap<FieldPath, GuardVal> = extra
            .assignments
            .into_iter()
            .filter(|(k, _)| !k.is_state())
            .collect();
        if !filtered.is_empty() {
            *slot = Some(GuardWitnesses {
                assignments: filtered,
            });
        }
    }
}

fn reconstruct_trace(nodes: &[BfsNode], mut cursor: usize) -> Vec<StepAction> {
    let mut rev = Vec::new();
    while let Some(node) = nodes.get(cursor) {
        if let Some(ref act) = node.action {
            rev.push(act.clone());
        }
        let Some(parent) = node.parent else {
            break;
        };
        cursor = parent;
    }
    rev.reverse();
    rev
}

fn check_never_invariant(
    model: &TefsmModel,
    machine: &CompiledMachine,
    inv: &InvariantConfig,
    never_raw: &str,
    config: &CheckConfig,
    registry: &MockRegistry,
    output: &mut TefsmOutput,
) {
    let all_states = machine.state_names();
    if let Some((forbidden_src, anchor_src)) = split_past_ltl_after(never_raw) {
        // Past-LTL `never: "<forbidden> after <anchor>"` with 1-bit history monitor
        let Ok(forbidden_expr) = parse_guard_expr(forbidden_src) else {
            push_unchecked_invariant(inv, &format!("cannot parse `{forbidden_src}`"), output);
            return;
        };
        let Ok(anchor_expr) = parse_guard_expr(anchor_src) else {
            push_unchecked_invariant(inv, &format!("cannot parse `{anchor_src}`"), output);
            return;
        };

        let outcome = run_bfs_safety(
            machine,
            config,
            |init_idx| {
                let anchor_holds = machine
                    .states
                    .get(init_idx)
                    .and_then(|s| {
                        predicate_satisfiable_in_state(&anchor_expr, &s.name, &all_states, None)
                    })
                    .is_some();
                (u64::from(anchor_holds), false)
            },
            |to_idx, prev_seen, action| {
                if prev_seen == 0 {
                    return None;
                }
                let st = machine.states.get(to_idx)?;
                let edge_guard = action_guard_expr(machine, action);
                predicate_satisfiable_in_state(&forbidden_expr, &st.name, &all_states, edge_guard)
                    .map(Some)
            },
            |to_idx, prev_seen, action| {
                if prev_seen != 0 {
                    return 1;
                }
                let edge_guard = action_guard_expr(machine, Some(action));
                let holds = machine
                    .states
                    .get(to_idx)
                    .and_then(|s| {
                        predicate_satisfiable_in_state(
                            &anchor_expr,
                            &s.name,
                            &all_states,
                            edge_guard,
                        )
                    })
                    .is_some();
                u64::from(holds)
            },
        );

        record_safety_outcome(
            model,
            machine,
            inv,
            "invariant-never",
            format!("invariant `{}` violated: `{never_raw}`", inv.id),
            format!("never `{never_raw}`"),
            outcome,
            registry,
            output,
        );
    } else {
        // Plain `never: "<forbidden>"`
        let Ok(forbidden_expr) = parse_guard_expr(never_raw) else {
            push_unchecked_invariant(inv, &format!("cannot parse `{never_raw}`"), output);
            return;
        };

        let outcome = run_bfs_safety(
            machine,
            config,
            |init_idx| {
                let bad = machine
                    .states
                    .get(init_idx)
                    .and_then(|s| {
                        predicate_satisfiable_in_state(&forbidden_expr, &s.name, &all_states, None)
                    })
                    .is_some();
                (0, bad)
            },
            |to_idx, _, action| {
                let st = machine.states.get(to_idx)?;
                let edge_guard = action_guard_expr(machine, action);
                predicate_satisfiable_in_state(&forbidden_expr, &st.name, &all_states, edge_guard)
                    .map(Some)
            },
            |_, _, _| 0,
        );

        record_safety_outcome(
            model,
            machine,
            inv,
            "invariant-never",
            format!("invariant `{}` violated: `{never_raw}` became true", inv.id),
            format!("never `{never_raw}`"),
            outcome,
            registry,
            output,
        );
    }
}

fn check_always_invariant(
    model: &TefsmModel,
    machine: &CompiledMachine,
    inv: &InvariantConfig,
    always_raw: &str,
    config: &CheckConfig,
    registry: &MockRegistry,
    output: &mut TefsmOutput,
) {
    let Ok(always_expr) = parse_guard_expr(always_raw) else {
        push_unchecked_invariant(inv, &format!("cannot parse `{always_raw}`"), output);
        return;
    };
    let negated = GuardExpr::Not(Box::new(always_expr));
    let all_states = machine.state_names();

    let outcome = run_bfs_safety(
        machine,
        config,
        |init_idx| {
            let bad = machine
                .states
                .get(init_idx)
                .and_then(|s| predicate_satisfiable_in_state(&negated, &s.name, &all_states, None))
                .is_some();
            (0, bad)
        },
        |to_idx, _, action| {
            let st = machine.states.get(to_idx)?;
            let edge_guard = action_guard_expr(machine, action);
            predicate_satisfiable_in_state(&negated, &st.name, &all_states, edge_guard).map(Some)
        },
        |_, _, _| 0,
    );

    record_safety_outcome(
        model,
        machine,
        inv,
        "invariant-always",
        format!(
            "invariant `{}` violated: `always: {always_raw}` falsified",
            inv.id
        ),
        format!("always `{always_raw}`"),
        outcome,
        registry,
        output,
    );
}

fn check_precedes_invariant(
    model: &TefsmModel,
    machine: &CompiledMachine,
    inv: &InvariantConfig,
    rule: &ferrimock::config::invariants::PrecedesRule,
    config: &CheckConfig,
    registry: &MockRegistry,
    output: &mut TefsmOutput,
) {
    let Ok(before_m) = StateOrEventMatcher::parse(machine, rule.before.as_str()) else {
        push_unchecked_invariant(
            inv,
            &format!(
                "unknown state/event/predicate `{}` in `precedes.before`",
                rule.before
            ),
            output,
        );
        return;
    };
    let Ok(target_m) = StateOrEventMatcher::parse(machine, rule.target.as_str()) else {
        push_unchecked_invariant(
            inv,
            &format!(
                "unknown state/event/predicate `{}` in `precedes.target`",
                rule.target
            ),
            output,
        );
        return;
    };

    let within_ms = match &rule.within {
        Some(w) => match parse_duration(w.as_str()) {
            Ok(d) => Some(u64::try_from(d.as_millis()).unwrap_or(u64::MAX)),
            Err(e) => {
                push_unchecked_invariant(
                    inv,
                    &format!("invalid `precedes.within` duration: {e}"),
                    output,
                );
                return;
            }
        },
        None => None,
    };

    // Monitor encoding:
    // bit 0: seen_before
    // bits 1..63: elapsed_since_before_ms (if `within` is set, capped at limit_ms + 1)
    let outcome = run_bfs_safety(
        machine,
        config,
        |init_idx| {
            let seen = before_m.matches_state(machine, init_idx, None).is_some();
            let hit_target = target_m.matches_state(machine, init_idx, None).is_some();
            (u64::from(seen), hit_target && !seen)
        },
        |to_idx, prev_mon, action| {
            let mut seen = (prev_mon & 1) != 0;
            let mut elapsed = prev_mon >> 1;

            if let Some(StepAction::Event {
                from_idx, event, ..
            }) = action
            {
                if seen && let Some(limit) = within_ms {
                    let wait_ms = machine
                        .states
                        .get(*from_idx)
                        .and_then(CompiledState::min_timer_delay_ms)
                        .map_or_else(|| limit.saturating_add(1), |d| d.saturating_sub(1));
                    elapsed = elapsed.saturating_add(wait_ms).min(limit.saturating_add(1));
                }
                if before_m.matches_event(event) {
                    seen = true;
                    elapsed = 0;
                }
            }
            if let Some(StepAction::Timer { delay_ms, .. }) = action
                && seen
                && let Some(limit) = within_ms
            {
                elapsed = elapsed
                    .saturating_add(*delay_ms)
                    .min(limit.saturating_add(1));
            }

            let edge_guard = action_guard_expr(machine, action);
            let event_hit_target = matches!(
                action,
                Some(StepAction::Event { event, .. }) if target_m.matches_event(event)
            );
            let state_hit_target = target_m.matches_state(machine, to_idx, edge_guard);

            if event_hit_target || state_hit_target.is_some() {
                if !seen {
                    return Some(state_hit_target);
                }
                if let Some(limit) = within_ms
                    && elapsed > limit
                {
                    return Some(state_hit_target);
                }
            }
            None
        },
        |to_idx, prev_mon, action| {
            let mut seen = (prev_mon & 1) != 0;
            let mut elapsed = prev_mon >> 1;
            let edge_guard = action_guard_expr(machine, Some(action));

            if let StepAction::Event {
                from_idx, event, ..
            } = action
            {
                if seen && let Some(limit) = within_ms {
                    let wait_ms = machine
                        .states
                        .get(*from_idx)
                        .and_then(CompiledState::min_timer_delay_ms)
                        .map_or_else(|| limit.saturating_add(1), |d| d.saturating_sub(1));
                    elapsed = elapsed.saturating_add(wait_ms).min(limit.saturating_add(1));
                }
                if before_m.matches_event(event) {
                    seen = true;
                    elapsed = 0;
                }
            }
            if before_m
                .matches_state(machine, to_idx, edge_guard)
                .is_some()
            {
                seen = true;
                elapsed = 0;
            }
            if let StepAction::Timer { delay_ms, .. } = action
                && seen
                && let Some(limit) = within_ms
            {
                elapsed = elapsed
                    .saturating_add(*delay_ms)
                    .min(limit.saturating_add(1));
            }
            (elapsed << 1) | u64::from(seen)
        },
    );

    record_safety_outcome(
        model,
        machine,
        inv,
        "invariant-precedes",
        format!(
            "invariant `{}` violated: `{}` reached without preceding `{}`",
            inv.id, rule.target, rule.before
        ),
        format!("`{}` must precede `{}`", rule.before, rule.target),
        outcome,
        registry,
        output,
    );
}

fn check_forbid_until_invariant(
    model: &TefsmModel,
    machine: &CompiledMachine,
    inv: &InvariantConfig,
    anchor_raw: &str,
    rule: &ferrimock::config::invariants::ForbidUntilRule,
    config: &CheckConfig,
    registry: &MockRegistry,
    output: &mut TefsmOutput,
) {
    let Ok(anchor_m) = StateOrEventMatcher::parse(machine, anchor_raw) else {
        push_unchecked_invariant(
            inv,
            &format!("invalid `after:` anchor `{anchor_raw}`"),
            output,
        );
        return;
    };
    let Ok(cooldown) = parse_duration(rule.elapsed.as_str()) else {
        push_unchecked_invariant(
            inv,
            &format!("invalid `forbid_until.elapsed` duration `{}`", rule.elapsed),
            output,
        );
        return;
    };
    let cooldown_ms = u64::try_from(cooldown.as_millis()).unwrap_or(u64::MAX);

    // Monitor: bit 0 = anchor_active, bits 1.. = elapsed_ms capped at cooldown_ms
    let outcome = run_bfs_safety(
        machine,
        config,
        |init_idx| {
            let active = anchor_m.matches_state(machine, init_idx, None).is_some();
            (u64::from(active), false)
        },
        |_to_idx, prev_mon, action| {
            let active = (prev_mon & 1) != 0;
            let elapsed = prev_mon >> 1;
            if active
                && elapsed < cooldown_ms
                && let Some(StepAction::Event { event, .. }) = action
                && event == rule.event.as_str()
            {
                return Some(None);
            }
            None
        },
        |to_idx, prev_mon, action| {
            let mut active = (prev_mon & 1) != 0;
            let mut elapsed = prev_mon >> 1;
            let edge_guard = action_guard_expr(machine, Some(action));
            match action {
                StepAction::Event { event, .. } => {
                    if anchor_m.matches_event(event)
                        || anchor_m
                            .matches_state(machine, to_idx, edge_guard)
                            .is_some()
                    {
                        active = true;
                        elapsed = 0;
                    }
                }
                StepAction::Timer { delay_ms, .. } => {
                    if active {
                        elapsed = elapsed.saturating_add(*delay_ms).min(cooldown_ms);
                    }
                    if anchor_m.matches_state(machine, to_idx, None).is_some() {
                        active = true;
                        elapsed = 0;
                    }
                }
                StepAction::DeadlineExpired { .. } => {}
            }
            (elapsed << 1) | u64::from(active)
        },
    );

    record_safety_outcome(
        model,
        machine,
        inv,
        "invariant-forbid-until",
        format!(
            "invariant `{}` violated: event `{}` fired before `{}` elapsed after `{anchor_raw}`",
            inv.id, rule.event, rule.elapsed
        ),
        format!(
            "forbid `{}` until `{}` after `{anchor_raw}`",
            rule.event, rule.elapsed
        ),
        outcome,
        registry,
        output,
    );
}

// --- Liveness (Couvreur/Tarjan SCC with Weak Fairness) & Bounded-Response Explorer ---

fn check_eventually_invariant(
    model: &TefsmModel,
    machine: &CompiledMachine,
    inv: &InvariantConfig,
    rule: &ferrimock::config::invariants::EventuallyRule,
    config: &CheckConfig,
    registry: &MockRegistry,
    output: &mut TefsmOutput,
) {
    let Ok(trigger_m) = StateOrEventMatcher::parse(machine, rule.trigger.as_str()) else {
        push_unchecked_invariant(
            inv,
            &format!("invalid `eventually.trigger` `{}`", rule.trigger),
            output,
        );
        return;
    };
    let Ok(target_m) = StateOrEventMatcher::parse(machine, rule.target.as_str()) else {
        push_unchecked_invariant(
            inv,
            &format!("invalid `eventually.target` `{}`", rule.target),
            output,
        );
        return;
    };

    if let Some(ref within_raw) = rule.within {
        let Ok(dur) = parse_duration(within_raw.as_str()) else {
            push_unchecked_invariant(
                inv,
                &format!("invalid `eventually.within` duration `{within_raw}`"),
                output,
            );
            return;
        };
        let limit_ms = u64::try_from(dur.as_millis()).unwrap_or(u64::MAX);
        check_bounded_response(
            model,
            machine,
            inv,
            &trigger_m,
            &target_m,
            limit_ms,
            within_raw.as_str(),
            config,
            registry,
            output,
        );
    } else {
        check_unbounded_liveness(
            model, machine, inv, &trigger_m, &target_m, config, registry, output,
        );
    }
}

#[derive(Clone)]
struct TimedNode {
    state_idx: usize,
    active: bool,
    elapsed_ms: u64,
    parent: Option<usize>,
    action: Option<StepAction>,
    depth: usize,
}

fn check_bounded_response(
    model: &TefsmModel,
    machine: &CompiledMachine,
    inv: &InvariantConfig,
    trigger_m: &StateOrEventMatcher,
    target_m: &StateOrEventMatcher,
    limit_ms: u64,
    within_label: &str,
    config: &CheckConfig,
    registry: &MockRegistry,
    output: &mut TefsmOutput,
) {
    if machine.states.is_empty() {
        output.proved_count += 1;
        return;
    }

    let init_idx = machine.initial_state;
    let init_trigger = trigger_m.matches_state(machine, init_idx, None).is_some();
    let init_target = target_m.matches_state(machine, init_idx, None).is_some();
    let init_active = init_trigger && !init_target;

    let mut nodes: Vec<TimedNode> = vec![TimedNode {
        state_idx: init_idx,
        active: init_active,
        elapsed_ms: 0,
        parent: None,
        action: None,
        depth: 0,
    }];
    let mut visited: FxHashSet<(usize, bool, u64)> = FxHashSet::default();
    visited.insert((init_idx, init_active, 0));
    let mut queue: VecDeque<usize> = VecDeque::new();
    queue.push_back(0);

    let mut budget_hit = false;
    let mut max_depth_seen = 0usize;

    let reconstruct = |nodes: &[TimedNode], mut cur: usize| -> Vec<StepAction> {
        let mut rev = Vec::new();
        while let Some(n) = nodes.get(cur) {
            if let Some(ref a) = n.action {
                rev.push(a.clone());
            }
            let Some(p) = n.parent else {
                break;
            };
            cur = p;
        }
        rev.reverse();
        rev
    };

    while let Some(node_idx) = queue.pop_front() {
        let Some(node) = nodes.get(node_idx) else {
            continue;
        };
        let curr_state = node.state_idx;
        let curr_active = node.active;
        let curr_elapsed = node.elapsed_ms;
        let curr_depth = node.depth;
        max_depth_seen = max_depth_seen.max(curr_depth);

        if curr_depth >= config.max_depth {
            budget_hit = true;
            continue;
        }

        let curr_min_timer = machine
            .states
            .get(curr_state)
            .and_then(CompiledState::min_timer_delay_ms);

        // If obligation is active and current state has NO urgent `after:` timer that fires
        // within remaining deadline, time can elapse past the deadline without any event!
        if curr_active {
            let remaining_budget = limit_ms.saturating_sub(curr_elapsed);
            if curr_min_timer.is_none() {
                let wait_step = StepAction::DeadlineExpired {
                    at_idx: curr_state,
                    waited_ms: remaining_budget.saturating_add(1),
                    limit_ms,
                };
                let mut trace = reconstruct(&nodes, node_idx);
                trace.push(wait_step);
                let ce = materialize_counterexample(
                    model,
                    machine,
                    &trace,
                    None,
                    registry,
                    format!(
                        "bounded response `{}` violated: no timer or forced transition reaches target within `{within_label}`",
                        inv.id
                    ),
                    format!("reach target within `{within_label}`"),
                );
                output.findings.push(CheckFinding {
                    code: "V034".to_string(),
                    rule: "invariant-bounded-response".to_string(),
                    category: CheckCategory::Invariant,
                    severity: invariant_severity(inv),
                    verdict: FindingVerdict::Violated,
                    subject: inv.id.to_string(),
                    message: format!(
                        "bounded response invariant `{}` violated on `{}`: state `{}` has no urgent timer ensuring target within `{within_label}`",
                        inv.id,
                        machine.name,
                        machine
                            .states
                            .get(curr_state)
                            .map_or("?", |s| s.name.as_str())
                    ),
                    location: None,
                    fix_hint: Some(format!(
                        "add an `after:` timer <= `{within_label}` ensuring progress toward the target"
                    )),
                    counterexample: Some(ce),
                });
                return;
            }
        }

        let transitions = active_transitions_from(machine, curr_state);
        for mut action in transitions {
            let to_idx = action_target(&action);
            let edge_guard = action_guard_expr(machine, Some(&action));
            let hit_target = matches!(
                &action,
                StepAction::Event { event, .. } if target_m.matches_event(event)
            ) || target_m
                .matches_state(machine, to_idx, edge_guard)
                .is_some();

            let hit_trigger = matches!(
                &action,
                StepAction::Event { event, .. } if trigger_m.matches_event(event)
            ) || trigger_m
                .matches_state(machine, to_idx, edge_guard)
                .is_some();

            // Timer-reset worst-case semantics:
            // At runtime (`machine.rs:876`), EVERY event resets `since = now_millis()`.
            // In state `s` with earliest timer `d_min`, an event can wait up to `d_min - 1` ms
            // before firing and resetting the clock in the target state!
            let new_elapsed = match &mut action {
                StepAction::Timer { delay_ms, .. } if curr_active => {
                    curr_elapsed.saturating_add(*delay_ms)
                }
                StepAction::Event { wait_before_ms, .. } if curr_active => {
                    let wait_ms = curr_min_timer.map_or(0, |d| d.saturating_sub(1));
                    if wait_ms > 0 {
                        *wait_before_ms = Some(wait_ms);
                    }
                    curr_elapsed.saturating_add(wait_ms)
                }
                _ if curr_active => curr_elapsed,
                _ => 0,
            };

            if curr_active && new_elapsed > limit_ms {
                let mut trace = reconstruct(&nodes, node_idx);
                trace.push(action);
                let ce = materialize_counterexample(
                    model,
                    machine,
                    &trace,
                    None,
                    registry,
                    format!(
                        "bounded response `{}` violated: elapsed {new_elapsed}ms exceeds SLA `{within_label}` ({limit_ms}ms)",
                        inv.id
                    ),
                    format!("reach target within `{within_label}` ({limit_ms}ms)"),
                );
                output.findings.push(CheckFinding {
                    code: "V034".to_string(),
                    rule: "invariant-bounded-response".to_string(),
                    category: CheckCategory::Invariant,
                    severity: invariant_severity(inv),
                    verdict: FindingVerdict::Violated,
                    subject: inv.id.to_string(),
                    message: format!(
                        "bounded response invariant `{}` violated on `{}`: elapsed {new_elapsed}ms exceeds `{within_label}` ({limit_ms}ms)",
                        inv.id, machine.name
                    ),
                    location: None,
                    fix_hint: Some(format!(
                        "reduce `after:` timer duration(s) or prevent clock-resetting event loops so total latency stays <= `{within_label}`"
                    )),
                    counterexample: Some(ce),
                });
                return;
            }

            let (next_active, next_elapsed) = if hit_target {
                (false, 0)
            } else if curr_active {
                (true, new_elapsed)
            } else if hit_trigger {
                (true, 0)
            } else {
                (false, 0)
            };

            // Positive-time cycle detection while obligation is active:
            // If `(to_idx, true)` already appears on the ancestor path with strictly smaller
            // `elapsed_ms`, repeating that clock-resetting cycle pushes elapsed time past ANY
            // finite `limit_ms`! Emit a concrete lasso counterexample immediately.
            if next_active {
                let mut ancestor = Some(node_idx);
                let mut ancestor_cycle_node: Option<usize> = None;
                while let Some(a_idx) = ancestor {
                    let Some(a_node) = nodes.get(a_idx) else {
                        break;
                    };
                    if !a_node.active {
                        break;
                    }
                    if a_node.state_idx == to_idx && next_elapsed > a_node.elapsed_ms {
                        ancestor_cycle_node = Some(a_idx);
                        break;
                    }
                    ancestor = a_node.parent;
                }
                if let Some(cycle_start_node) = ancestor_cycle_node {
                    let prefix_len = nodes.get(cycle_start_node).map_or(0, |n| n.depth);
                    let mut trace = reconstruct(&nodes, node_idx);
                    trace.push(action);
                    let delta_per_loop = next_elapsed
                        .saturating_sub(nodes.get(cycle_start_node).map_or(0, |n| n.elapsed_ms));
                    let ce = materialize_counterexample(
                        model,
                        machine,
                        &trace,
                        Some(prefix_len),
                        registry,
                        format!(
                            "bounded response `{}` violated: clock-resetting cycle adds +{delta_per_loop}ms per iteration and exceeds `{within_label}` ({limit_ms}ms)",
                            inv.id
                        ),
                        format!("reach target within `{within_label}` ({limit_ms}ms)"),
                    );
                    output.findings.push(CheckFinding {
                        code: "V034".to_string(),
                        rule: "invariant-bounded-response".to_string(),
                        category: CheckCategory::Invariant,
                        severity: invariant_severity(inv),
                        verdict: FindingVerdict::Violated,
                        subject: inv.id.to_string(),
                        message: format!(
                            "bounded response invariant `{}` violated on `{}`: clock-resetting cycle adds +{delta_per_loop}ms per loop, exceeding `{within_label}` ({limit_ms}ms)",
                            inv.id, machine.name
                        ),
                        location: None,
                        fix_hint: Some(format!(
                            "remove or bound clock-resetting event cycle so target is guaranteed within `{within_label}`"
                        )),
                        counterexample: Some(ce),
                    });
                    return;
                }
            }

            if visited.insert((to_idx, next_active, next_elapsed)) {
                if visited.len() > config.max_states {
                    budget_hit = true;
                    continue;
                }
                let next_idx = nodes.len();
                nodes.push(TimedNode {
                    state_idx: to_idx,
                    active: next_active,
                    elapsed_ms: next_elapsed,
                    parent: Some(node_idx),
                    action: Some(action),
                    depth: curr_depth + 1,
                });
                queue.push_back(next_idx);
            }
        }
    }

    if budget_hit {
        output.bounded_ok_count += 1;
        output.findings.push(CheckFinding {
            code: "V034".to_string(),
            rule: "invariant-bounded-ok".to_string(),
            category: CheckCategory::Invariant,
            severity: DiagnosticSeverity::Info,
            verdict: FindingVerdict::BoundedOk,
            subject: inv.id.to_string(),
            message: format!(
                "bounded response `{}` held up to depth {max_depth_seen} ({} states explored)",
                inv.id,
                visited.len()
            ),
            location: None,
            fix_hint: None,
            counterexample: None,
        });
    } else {
        output.proved_count += 1;
    }
}

#[derive(Clone)]
struct ProdNode {
    state_idx: usize,
    active: bool,
    parent: Option<usize>,
    parent_action: Option<StepAction>,
    depth: usize,
    outgoing: Vec<(usize, StepAction)>,
}

fn check_unbounded_liveness(
    model: &TefsmModel,
    machine: &CompiledMachine,
    inv: &InvariantConfig,
    trigger_m: &StateOrEventMatcher,
    target_m: &StateOrEventMatcher,
    config: &CheckConfig,
    registry: &MockRegistry,
    output: &mut TefsmOutput,
) {
    if machine.states.is_empty() {
        output.proved_count += 1;
        return;
    }

    let init_idx = machine.initial_state;
    let init_trigger = trigger_m.matches_state(machine, init_idx, None).is_some();
    let init_target = target_m.matches_state(machine, init_idx, None).is_some();
    let init_active = init_trigger && !init_target;

    let mut nodes: Vec<ProdNode> = vec![ProdNode {
        state_idx: init_idx,
        active: init_active,
        parent: None,
        parent_action: None,
        depth: 0,
        outgoing: Vec::new(),
    }];
    let mut id_map: FxHashMap<(usize, bool), usize> = FxHashMap::default();
    id_map.insert((init_idx, init_active), 0);
    let mut queue: VecDeque<usize> = VecDeque::new();
    queue.push_back(0);

    let mut budget_hit = false;
    let mut max_depth_seen = 0usize;

    while let Some(u) = queue.pop_front() {
        let Some((curr_state, curr_active, curr_depth)) =
            nodes.get(u).map(|n| (n.state_idx, n.active, n.depth))
        else {
            continue;
        };
        max_depth_seen = max_depth_seen.max(curr_depth);

        let transitions = active_transitions_from(machine, curr_state);
        let mut edges_out = Vec::new();
        for action in transitions {
            let to_idx = action_target(&action);
            let edge_guard = action_guard_expr(machine, Some(&action));
            let hit_target = matches!(
                &action,
                StepAction::Event { event, .. } if target_m.matches_event(event)
            ) || target_m
                .matches_state(machine, to_idx, edge_guard)
                .is_some();
            let hit_trigger = matches!(
                &action,
                StepAction::Event { event, .. } if trigger_m.matches_event(event)
            ) || trigger_m
                .matches_state(machine, to_idx, edge_guard)
                .is_some();

            let next_active = if hit_target {
                false
            } else if curr_active {
                true
            } else {
                hit_trigger
            };

            let v = if let Some(&existing) = id_map.get(&(to_idx, next_active)) {
                existing
            } else {
                if curr_depth >= config.max_depth || nodes.len() >= config.max_states {
                    budget_hit = true;
                    continue;
                }
                let new_id = nodes.len();
                nodes.push(ProdNode {
                    state_idx: to_idx,
                    active: next_active,
                    parent: Some(u),
                    parent_action: Some(action.clone()),
                    depth: curr_depth + 1,
                    outgoing: Vec::new(),
                });
                id_map.insert((to_idx, next_active), new_id);
                queue.push_back(new_id);
                new_id
            };
            edges_out.push((v, action));
        }

        if let Some(node_mut) = nodes.get_mut(u) {
            node_mut.outgoing = edges_out;
        }
    }

    let reconstruct_prefix = |nodes: &[ProdNode], mut cur: usize| -> Vec<StepAction> {
        let mut rev = Vec::new();
        while let Some(n) = nodes.get(cur) {
            if let Some(ref a) = n.parent_action {
                rev.push(a.clone());
            }
            let Some(p) = n.parent else {
                break;
            };
            cur = p;
        }
        rev.reverse();
        rev
    };

    // 1. Check reachable deadlocks where `obligation_active == true`
    if let Some((dead_id, dead_node)) = nodes
        .iter()
        .enumerate()
        .find(|(_, n)| n.active && n.outgoing.is_empty())
    {
        let trace = reconstruct_prefix(&nodes, dead_id);
        let st_name = machine
            .states
            .get(dead_node.state_idx)
            .map_or("?", |s| s.name.as_str());
        let ce = materialize_counterexample(
            model,
            machine,
            &trace,
            None,
            registry,
            format!(
                "liveness `{}` violated: deadlocked in `{}.{st_name}` before reaching target",
                inv.id, machine.name
            ),
            "eventually reach target after trigger".to_string(),
        );
        output.findings.push(CheckFinding {
            code: "V034".to_string(),
            rule: "invariant-eventually".to_string(),
            category: CheckCategory::Invariant,
            severity: invariant_severity(inv),
            verdict: FindingVerdict::Violated,
            subject: inv.id.to_string(),
            message: format!(
                "liveness invariant `{}` violated on `{}`: deadlocked in `{st_name}` without ever reaching target",
                inv.id, machine.name
            ),
            location: None,
            fix_hint: Some(format!(
                "add an outgoing transition or `after:` timer from `{st_name}` toward the target"
            )),
            counterexample: Some(ce),
        });
        return;
    }

    // 2. Iterative Tarjan SCC on the `obligation_active == true` subgraph
    let active_adj: Vec<Vec<usize>> = nodes
        .iter()
        .map(|n| {
            if n.active {
                n.outgoing
                    .iter()
                    .filter(|(v, _)| nodes.get(*v).is_some_and(|vn| vn.active))
                    .map(|&(v, _)| v)
                    .collect()
            } else {
                Vec::new()
            }
        })
        .collect();

    let sccs = tarjan_sccs(&active_adj);
    for scc in sccs {
        let is_nontrivial = if scc.len() >= 2 {
            true
        } else if let Some(&only) = scc.first() {
            active_adj
                .get(only)
                .is_some_and(|nbrs| nbrs.contains(&only))
        } else {
            false
        };
        if !is_nontrivial {
            continue;
        }
        // Confirm all nodes in this SCC have `active == true`
        if !scc
            .iter()
            .all(|&id| nodes.get(id).is_some_and(|n| n.active))
        {
            continue;
        }

        let scc_set: FxHashSet<usize> = scc.iter().copied().collect();

        // Weak Fairness of Urgent `after:` Timers with Runtime Timer-Reset Semantics:
        // At runtime (`ferrimock/src/core/machine.rs:876`), EVERY event transition resets
        // `since = now_millis()`. Therefore, ANY SCC containing an internal event transition
        // (such as `A --retry--> A` or `A --e1--> B --e2--> A`) CAN reset the clock forever
        // and starve an escaping `after:` timer indefinitely!
        // Only treat an SCC as unfair (escaped by urgent timer) when it has ZERO internal
        // event transitions AND every state has an escaping timer with no internal timer.
        let has_internal_event = scc.iter().any(|&u| {
            nodes.get(u).is_some_and(|n| {
                n.outgoing
                    .iter()
                    .any(|(v, act)| matches!(act, StepAction::Event { .. }) && scc_set.contains(v))
            })
        });
        let starves_urgent_timer = !has_internal_event
            && scc.iter().all(|&u| {
                nodes.get(u).is_some_and(|n| {
                    let has_escaping_timer = n.outgoing.iter().any(|(v, act)| {
                        matches!(act, StepAction::Timer { .. }) && !scc_set.contains(v)
                    });
                    let has_internal_timer = n.outgoing.iter().any(|(v, act)| {
                        matches!(act, StepAction::Timer { .. }) && scc_set.contains(v)
                    });
                    has_escaping_timer && !has_internal_timer
                })
            });
        if starves_urgent_timer {
            continue;
        }

        // Fair accepting cycle found! Reconstruct minimal lasso: stem + shortest cycle.
        let Some(&entry_id) = scc
            .iter()
            .min_by_key(|&&id| nodes.get(id).map_or(usize::MAX, |n| n.depth))
        else {
            continue;
        };

        let mut trace = reconstruct_prefix(&nodes, entry_id);
        let loop_start = trace.len();
        let outgoing_by_node: Vec<Vec<(usize, StepAction)>> =
            nodes.iter().map(|n| n.outgoing.clone()).collect();
        let cycle_actions = find_shortest_cycle_in_scc_edges(&outgoing_by_node, entry_id, &scc_set);
        trace.extend(cycle_actions);

        let cycle_state_names: Vec<&str> = scc
            .iter()
            .filter_map(|&id| {
                let st_idx = nodes.get(id)?.state_idx;
                machine.states.get(st_idx).map(|s| s.name.as_str())
            })
            .collect();

        let ce = materialize_counterexample(
            model,
            machine,
            &trace,
            Some(loop_start),
            registry,
            format!(
                "liveness `{}` violated: livelock cycle [{}] never reaches target",
                inv.id,
                cycle_state_names.join(" <-> ")
            ),
            "eventually reach target after trigger".to_string(),
        );

        output.findings.push(CheckFinding {
            code: "V034".to_string(),
            rule: "invariant-eventually".to_string(),
            category: CheckCategory::Invariant,
            severity: invariant_severity(inv),
            verdict: FindingVerdict::Violated,
            subject: inv.id.to_string(),
            message: format!(
                "liveness invariant `{}` violated on `{}`: reachable livelock cycle [{}] never reaches target",
                inv.id,
                machine.name,
                cycle_state_names.join(" <-> ")
            ),
            location: None,
            fix_hint: Some(
                "add an urgent `after:` timer escape or remove the unbounded retry cycle"
                    .to_string(),
            ),
            counterexample: Some(ce),
        });
        return;
    }

    if budget_hit {
        output.bounded_ok_count += 1;
        output.findings.push(CheckFinding {
            code: "V034".to_string(),
            rule: "invariant-bounded-ok".to_string(),
            category: CheckCategory::Invariant,
            severity: DiagnosticSeverity::Info,
            verdict: FindingVerdict::BoundedOk,
            subject: inv.id.to_string(),
            message: format!(
                "liveness invariant `{}` held up to depth {max_depth_seen} ({} states explored)",
                inv.id,
                nodes.len()
            ),
            location: None,
            fix_hint: None,
            counterexample: None,
        });
    } else {
        output.proved_count += 1;
    }
}

/// Find the shortest non-empty directed cycle starting and ending at `start` inside `scc_set`.
fn find_shortest_cycle_in_scc<N>(
    nodes: &[N],
    start: usize,
    scc_set: &FxHashSet<usize>,
) -> Vec<StepAction>
where
    N: HasOutgoingActions,
{
    let mut visited: FxHashSet<usize> = FxHashSet::default();
    let mut parent: FxHashMap<usize, (usize, StepAction)> = FxHashMap::default();
    let mut queue: VecDeque<usize> = VecDeque::new();

    if let Some(start_node) = nodes.get(start) {
        for (v, act) in start_node.outgoing_actions() {
            if !scc_set.contains(v) {
                continue;
            }
            if *v == start {
                return vec![act.clone()];
            }
            if visited.insert(*v) {
                parent.insert(*v, (start, act.clone()));
                queue.push_back(*v);
            }
        }
    }

    while let Some(u) = queue.pop_front() {
        let Some(u_node) = nodes.get(u) else {
            continue;
        };
        for (v, act) in u_node.outgoing_actions() {
            if !scc_set.contains(v) {
                continue;
            }
            if *v == start {
                let mut rev = vec![act.clone()];
                let mut cur = u;
                while cur != start {
                    if let Some((p, p_act)) = parent.get(&cur) {
                        rev.push(p_act.clone());
                        cur = *p;
                    } else {
                        break;
                    }
                }
                rev.reverse();
                return rev;
            }
            if visited.insert(*v) {
                parent.insert(*v, (u, act.clone()));
                queue.push_back(*v);
            }
        }
    }
    Vec::new()
}

trait HasOutgoingActions {
    fn outgoing_actions(&self) -> &[(usize, StepAction)];
}

// ============================================================================
// Iterative Tarjan Strongly Connected Components (SCC)
// ============================================================================

/// Iterative Tarjan's SCC algorithm (no recursion, safe for deep state spaces).
fn tarjan_sccs(adj: &[Vec<usize>]) -> Vec<Vec<usize>> {
    let n = adj.len();
    let mut index_counter = 0usize;
    let mut indices: Vec<Option<usize>> = vec![None; n];
    let mut lowlink: Vec<usize> = vec![0; n];
    let mut on_stack: Vec<bool> = vec![false; n];
    let mut tarjan_stack: Vec<usize> = Vec::new();
    let mut sccs: Vec<Vec<usize>> = Vec::new();

    for start in 0..n {
        if indices.get(start).copied().flatten().is_some() {
            continue;
        }
        // Call frame: (node, next_neighbor_idx)
        let mut call_stack: Vec<(usize, usize)> = vec![(start, 0)];
        if let Some(slot) = indices.get_mut(start) {
            *slot = Some(index_counter);
        }
        if let Some(slot) = lowlink.get_mut(start) {
            *slot = index_counter;
        }
        index_counter += 1;
        tarjan_stack.push(start);
        if let Some(slot) = on_stack.get_mut(start) {
            *slot = true;
        }

        while let Some((v, next_i)) = call_stack.pop() {
            let nbr_opt = adj.get(v).and_then(|nbrs| nbrs.get(next_i).copied());
            if let Some(w) = nbr_opt {
                call_stack.push((v, next_i + 1));
                if indices.get(w).copied().flatten().is_none() {
                    if let Some(slot) = indices.get_mut(w) {
                        *slot = Some(index_counter);
                    }
                    if let Some(slot) = lowlink.get_mut(w) {
                        *slot = index_counter;
                    }
                    index_counter += 1;
                    tarjan_stack.push(w);
                    if let Some(slot) = on_stack.get_mut(w) {
                        *slot = true;
                    }
                    call_stack.push((w, 0));
                } else if on_stack.get(w).copied().unwrap_or(false)
                    && let Some(w_idx) = indices.get(w).copied().flatten()
                    && let Some(v_low) = lowlink.get_mut(v)
                {
                    *v_low = (*v_low).min(w_idx);
                }
            } else {
                let v_low = lowlink.get(v).copied().unwrap_or(0);
                let v_idx = indices.get(v).copied().flatten().unwrap_or(0);
                if v_low == v_idx {
                    let mut component = Vec::new();
                    while let Some(w) = tarjan_stack.pop() {
                        if let Some(slot) = on_stack.get_mut(w) {
                            *slot = false;
                        }
                        component.push(w);
                        if w == v {
                            break;
                        }
                    }
                    sccs.push(component);
                }
                if let Some(&(parent, _)) = call_stack.last()
                    && let Some(p_low) = lowlink.get_mut(parent)
                {
                    *p_low = (*p_low).min(v_low);
                }
            }
        }
    }

    sccs
}

// ============================================================================
// Counterexample Materialization, Helpers & Self-Verification
// ============================================================================

fn action_guard_expr<'a>(
    machine: &'a CompiledMachine,
    action: Option<&StepAction>,
) -> Option<&'a GuardExpr> {
    let StepAction::Event {
        guard: Some(g_name),
        ..
    } = action?
    else {
        return None;
    };
    machine.guards.get(g_name)?.parsed.as_ref()
}

fn push_unchecked_invariant(inv: &InvariantConfig, detail: &str, output: &mut TefsmOutput) {
    output.findings.push(CheckFinding {
        code: "U034".to_string(),
        rule: "unchecked-invariant".to_string(),
        category: CheckCategory::Invariant,
        severity: DiagnosticSeverity::Info,
        verdict: FindingVerdict::Unchecked,
        subject: inv.id.to_string(),
        message: format!("invariant `{}` could not be checked: {detail}", inv.id),
        location: None,
        fix_hint: None,
        counterexample: None,
    });
}

fn record_safety_outcome(
    model: &TefsmModel,
    machine: &CompiledMachine,
    inv: &InvariantConfig,
    rule_name: &str,
    violation_msg: String,
    expected_note: String,
    outcome: SafetyOutcome,
    registry: &MockRegistry,
    output: &mut TefsmOutput,
) {
    match outcome {
        SafetyOutcome::Proved => {
            output.proved_count += 1;
        }
        SafetyOutcome::Violated(trace) => {
            let ce = materialize_counterexample(
                model,
                machine,
                &trace,
                None,
                registry,
                violation_msg.clone(),
                expected_note,
            );
            output.findings.push(CheckFinding {
                code: "V034".to_string(),
                rule: rule_name.to_string(),
                category: CheckCategory::Invariant,
                severity: invariant_severity(inv),
                verdict: FindingVerdict::Violated,
                subject: inv.id.to_string(),
                message: violation_msg,
                location: None,
                fix_hint: Some(format!(
                    "restrict or guard the violating transition(s) on machine `{}`",
                    machine.name
                )),
                counterexample: Some(ce),
            });
        }
        SafetyOutcome::BoundedOk {
            depth,
            states_explored,
        } => {
            output.bounded_ok_count += 1;
            output.findings.push(CheckFinding {
                code: "V034".to_string(),
                rule: "invariant-bounded-ok".to_string(),
                category: CheckCategory::Invariant,
                severity: DiagnosticSeverity::Info,
                verdict: FindingVerdict::BoundedOk,
                subject: inv.id.to_string(),
                message: format!(
                    "invariant `{}` held up to depth {depth} ({states_explored} states explored)",
                    inv.id
                ),
                location: None,
                fix_hint: None,
                counterexample: None,
            });
        }
    }
}

fn shortest_trace_to_state(
    model: &TefsmModel,
    machine: &CompiledMachine,
    target_idx: usize,
    config: &CheckConfig,
    registry: &MockRegistry,
    summary: String,
    expected_note: String,
) -> Option<Counterexample> {
    let outcome = run_bfs_safety(
        machine,
        config,
        |init_idx| (0, init_idx == target_idx),
        |to_idx, _, _| {
            if to_idx == target_idx {
                Some(None)
            } else {
                None
            }
        },
        |_, _, _| 0,
    );
    match outcome {
        SafetyOutcome::Violated(trace) => Some(materialize_counterexample(
            model,
            machine,
            &trace,
            None,
            registry,
            summary,
            expected_note,
        )),
        SafetyOutcome::Proved | SafetyOutcome::BoundedOk { .. } => None,
    }
}

fn build_timer_cycle_lasso(
    model: &TefsmModel,
    machine: &CompiledMachine,
    entry_idx: usize,
    scc_set: &FxHashSet<usize>,
    timer_adj: &[Vec<(usize, u64)>],
    config: &CheckConfig,
    registry: &MockRegistry,
) -> Option<Counterexample> {
    // 1. Shortest stem from initial to `entry_idx`
    let mut trace = match run_bfs_safety(
        machine,
        config,
        |init| (0, init == entry_idx),
        |to_idx, _, _| {
            if to_idx == entry_idx {
                Some(None)
            } else {
                None
            }
        },
        |_, _, _| 0,
    ) {
        SafetyOutcome::Violated(stem) => stem,
        SafetyOutcome::Proved | SafetyOutcome::BoundedOk { .. } => Vec::new(),
    };
    let loop_start = trace.len();

    // 2. Shortest timer cycle from `entry_idx` back to `entry_idx` inside `scc_set`
    let mut visited: FxHashSet<usize> = FxHashSet::default();
    let mut parent: FxHashMap<usize, (usize, u64)> = FxHashMap::default();
    let mut queue: VecDeque<usize> = VecDeque::new();

    if let Some(edges) = timer_adj.get(entry_idx) {
        for &(v, d) in edges {
            if !scc_set.contains(&v) {
                continue;
            }
            if v == entry_idx {
                trace.push(StepAction::Timer {
                    from_idx: entry_idx,
                    to_idx: entry_idx,
                    delay_ms: d,
                });
                return Some(materialize_counterexample(
                    model,
                    machine,
                    &trace,
                    Some(loop_start),
                    registry,
                    format!("timer cycle detected on machine `{}`", machine.name),
                    "timers should converge without cycling indefinitely".to_string(),
                ));
            }
            if visited.insert(v) {
                parent.insert(v, (entry_idx, d));
                queue.push_back(v);
            }
        }
    }

    while let Some(u) = queue.pop_front() {
        let Some(edges) = timer_adj.get(u) else {
            continue;
        };
        for &(v, d) in edges {
            if !scc_set.contains(&v) {
                continue;
            }
            if v == entry_idx {
                let mut rev = vec![StepAction::Timer {
                    from_idx: u,
                    to_idx: entry_idx,
                    delay_ms: d,
                }];
                let mut cur = u;
                while cur != entry_idx {
                    if let Some(&(p, pd)) = parent.get(&cur) {
                        rev.push(StepAction::Timer {
                            from_idx: p,
                            to_idx: cur,
                            delay_ms: pd,
                        });
                        cur = p;
                    } else {
                        break;
                    }
                }
                rev.reverse();
                trace.extend(rev);
                return Some(materialize_counterexample(
                    model,
                    machine,
                    &trace,
                    Some(loop_start),
                    registry,
                    format!("timer cycle detected on machine `{}`", machine.name),
                    "timers should converge without cycling indefinitely".to_string(),
                ));
            }
            if visited.insert(v) {
                parent.insert(v, (u, d));
                queue.push_back(v);
            }
        }
    }

    None
}

fn materialize_counterexample(
    _model: &TefsmModel,
    machine: &CompiledMachine,
    trace: &[StepAction],
    loop_start: Option<usize>,
    registry: &MockRegistry,
    summary: String,
    expected_note: String,
) -> Counterexample {
    let instance_key = synthesize_instance_key_for_machine(machine);
    let mut steps = Vec::with_capacity(trace.len());
    let mut all_verified = true;

    let runtime_machine = registry.machines().get(&machine.name);
    let enabled_mocks = registry.get_enabled_mocks();

    for (idx, act) in trace.iter().enumerate() {
        let is_last = idx + 1 == trace.len();
        match act {
            StepAction::Event {
                from_idx,
                to_idx,
                event,
                guard,
                from_global,
                witness,
                wait_before_ms,
            } => {
                let from_name = machine
                    .states
                    .get(*from_idx)
                    .map_or("?", |s| s.name.as_str());
                let to_name = machine.states.get(*to_idx).map_or("?", |s| s.name.as_str());

                let (mut req, has_route_binding) =
                    if let Some(route) = machine.fire_route_for(event) {
                        let mut r = ConcreteRequest::new(
                            route.method.clone(),
                            materialize_route_path(
                                &route.path_template,
                                route.url_regex.as_deref(),
                                &instance_key,
                            ),
                        );
                        r.headers.extend(route.required_headers.clone());
                        if !route.required_query.is_empty() {
                            let q: Vec<String> = route
                                .required_query
                                .iter()
                                .map(|(k, v)| {
                                    format!("{}={}", urlencoding::encode(k), urlencoding::encode(v))
                                })
                                .collect();
                            r.url.push('?');
                            r.url.push_str(&q.join("&"));
                        }
                        (r, true)
                    } else {
                        (
                            ConcreteRequest::new(
                                "POST",
                                format!("/__machine/{}/{instance_key}/{event}", machine.name),
                            ),
                            false,
                        )
                    };

                if let Some(w) = witness {
                    w.apply_to_request(&mut req);
                }

                // Honest self-verification:
                // 1. Synthetic `/__machine/...` URLs without route bindings cannot be HTTP-verified!
                // 2. Real route bindings MUST match via live `MockMatcher` (`run_witness_against_mocks`)!
                if has_route_binding {
                    if run_witness_against_mocks(&enabled_mocks, &req).is_none() {
                        all_verified = false;
                    }
                } else {
                    all_verified = false;
                }

                // 3. Self-verify transition & guard against real `ferrimock::core::machine`
                if let Some(ref rm) = runtime_machine
                    && machine.is_drawn
                {
                    let edge_ok = rm
                        .edge(from_name, event)
                        .is_some_and(|e| e.target.as_str() == to_name);
                    if !edge_ok {
                        all_verified = false;
                    }
                    if let Some(g_name) = guard {
                        let (path, query) = req.path_and_query();
                        let hdrs = req.to_header_map();
                        let ctx = RequestContext::from_request(
                            &req.method,
                            path,
                            query,
                            &hdrs,
                            req.body.as_deref().map(str::as_bytes),
                        );
                        if !registry.machines().evaluate_guard(
                            &machine.name,
                            g_name,
                            &instance_key,
                            Some(&ctx),
                        ) {
                            all_verified = false;
                        }
                    }
                }

                let mut actual = format!("{}: {from_name} --{event}--> {to_name}", machine.name);
                if let Some(wait_ms) = wait_before_ms {
                    let _ = write!(actual, " (after waiting {wait_ms}ms, resetting timer)");
                }
                if let Some(g) = guard {
                    let _ = write!(actual, " [guard: {g}]");
                }
                if *from_global {
                    let _ = write!(actual, " (via global on.{event})");
                }

                steps.push(TraceStep {
                    request: req,
                    advance_clock_ms: *wait_before_ms,
                    expected_note: is_last.then(|| expected_note.clone()),
                    actual_note: Some(actual),
                });
            }
            StepAction::Timer {
                from_idx,
                to_idx,
                delay_ms,
            } => {
                let from_name = machine
                    .states
                    .get(*from_idx)
                    .map_or("?", |s| s.name.as_str());
                let to_name = machine.states.get(*to_idx).map_or("?", |s| s.name.as_str());

                let (req, has_route_binding) = if let Some(branch) = machine.branch_routes.first() {
                    (
                        ConcreteRequest::new(
                            branch.method.clone(),
                            materialize_route_path(
                                &branch.path_template,
                                branch.url_regex.as_deref(),
                                &instance_key,
                            ),
                        ),
                        true,
                    )
                } else {
                    (
                        ConcreteRequest::new(
                            "GET",
                            format!("/__machine/{}/{instance_key}", machine.name),
                        ),
                        false,
                    )
                };

                if has_route_binding {
                    if run_witness_against_mocks(&enabled_mocks, &req).is_none() {
                        all_verified = false;
                    }
                } else {
                    all_verified = false;
                }

                if let Some(ref rm) = runtime_machine {
                    let timer_ok = rm.get(from_name).is_some_and(|st| {
                        st.after.iter().any(|t| {
                            t.target.as_str() == to_name
                                && u64::try_from(t.after.as_millis()).unwrap_or(u64::MAX)
                                    == *delay_ms
                        })
                    });
                    if !timer_ok {
                        all_verified = false;
                    }
                }

                steps.push(TraceStep {
                    request: req,
                    advance_clock_ms: Some(*delay_ms),
                    expected_note: is_last.then(|| expected_note.clone()),
                    actual_note: Some(format!(
                        "clock += {delay_ms}ms; timer fired: {}: {from_name} --after:{delay_ms}ms--> {to_name}",
                        machine.name
                    )),
                });
            }
            StepAction::DeadlineExpired {
                at_idx,
                waited_ms,
                limit_ms,
            } => {
                all_verified = false;
                let at_name = machine.states.get(*at_idx).map_or("?", |s| s.name.as_str());
                let req = ConcreteRequest::new(
                    "GET",
                    format!("/__machine/{}/{instance_key}", machine.name),
                );
                steps.push(TraceStep {
                    request: req,
                    advance_clock_ms: Some(*waited_ms),
                    expected_note: Some(expected_note.clone()),
                    actual_note: Some(format!(
                        "clock += {waited_ms}ms (limit {limit_ms}ms) while stuck in `{}.{at_name}`",
                        machine.name
                    )),
                });
            }
        }
    }

    // If initial state itself violated the invariant (0-step trace), emit an initial observation step
    if steps.is_empty() {
        all_verified = false;
        let init_name = machine
            .states
            .get(machine.initial_state)
            .map_or("initial", |s| s.name.as_str());
        steps.push(TraceStep {
            request: ConcreteRequest::new(
                "GET",
                format!("/__machine/{}/{instance_key}", machine.name),
            ),
            advance_clock_ms: None,
            expected_note: Some(expected_note),
            actual_note: Some(format!(
                "initial state `{}.{init_name}` violates invariant",
                machine.name
            )),
        });
    }

    let timeline_ascii = Some(render_ascii_timeline(&steps, loop_start));
    Counterexample {
        summary,
        steps,
        loop_start,
        self_verified: all_verified && runtime_machine.is_some(),
        timeline_ascii,
    }
}

fn render_ascii_timeline(steps: &[TraceStep], loop_start: Option<usize>) -> String {
    let mut out = String::new();
    for (i, step) in steps.iter().enumerate() {
        let marker = if loop_start == Some(i) {
            "╔═[LOOP] "
        } else if loop_start.is_some_and(|ls| i > ls) {
            "║        "
        } else {
            "         "
        };
        let clock = step
            .advance_clock_ms
            .map_or_else(String::new, |ms| format!("[+{ms}ms] "));
        let note = step.actual_note.as_deref().unwrap_or("");
        let _ = writeln!(
            out,
            "{marker}#{i}: {clock}{} {}  // {note}",
            step.request.method, step.request.url
        );
    }
    if let Some(ls) = loop_start {
        let _ = writeln!(out, "╚═══════════> repeats from step #{ls}");
    }
    out
}

// Implement `HasOutgoingActions` via a small wrapper type used in liveness search.
struct LivenessNodeView<'a> {
    outgoing: &'a [(usize, StepAction)],
}

impl HasOutgoingActions for LivenessNodeView<'_> {
    fn outgoing_actions(&self) -> &[(usize, StepAction)] {
        self.outgoing
    }
}

// Re-bind the liveness cycle helper cleanly using a slice of outgoing edge vectors.
fn find_shortest_cycle_in_scc_edges(
    outgoing_by_node: &[Vec<(usize, StepAction)>],
    start: usize,
    scc_set: &FxHashSet<usize>,
) -> Vec<StepAction> {
    let views: Vec<LivenessNodeView<'_>> = outgoing_by_node
        .iter()
        .map(|edges| LivenessNodeView {
            outgoing: edges.as_slice(),
        })
        .collect();
    find_shortest_cycle_in_scc(&views, start, scc_set)
}

// ============================================================================
// Quint (.qnt) Spec Emitter
// ============================================================================

fn build_state_constructors(m: &CompiledMachine) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    let mut used = BTreeSet::new();
    for st in &m.states {
        let mut base = to_pascal_case(&st.name);
        if base.chars().next().is_none_or(|c| !c.is_ascii_uppercase()) {
            base = format!("S{base}");
        }
        let mut cand = base.clone();
        let mut suffix = 2usize;
        while !used.insert(cand.clone()) {
            cand = format!("{base}_{suffix}");
            suffix += 1;
        }
        map.insert(st.name.clone(), cand);
    }
    map
}

fn state_ctor(ctors: &BTreeMap<String, String>, state_name: &str) -> String {
    ctors.get(state_name).cloned().unwrap_or_else(|| {
        let base = to_pascal_case(state_name);
        if base.chars().next().is_some_and(|c| c.is_ascii_uppercase()) {
            base
        } else {
            format!("S{base}")
        }
    })
}

/// Emit a valid Quint (`.qnt`) module representing all machines and invariants in `model`.
#[must_use]
pub fn export_quint_model(model: &TefsmModel) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "// Auto-generated by ferrimock-verify TEFSM model checker"
    );
    let _ = writeln!(out, "module FerrimockMachines {{");

    if model.machines.is_empty() {
        let _ = writeln!(out, "  // No machines declared.");
        let _ = writeln!(out, "  action init = true");
        let _ = writeln!(out, "  action step = true");
        let _ = writeln!(out, "}}");
        return out;
    }

    // Build per-machine ADT sum-type constructor maps (`draft` -> `Draft`, etc.)
    let ctor_maps: BTreeMap<String, BTreeMap<String, String>> = model
        .machines
        .iter()
        .map(|m| (m.name.clone(), build_state_constructors(m)))
        .collect();

    // Track ALL history monitor booleans needed per machine (both states AND events!)
    // Value: `(raw_name, is_state)`
    let mut history_monitors: BTreeMap<String, BTreeMap<String, (String, bool)>> = BTreeMap::new();
    for inv in &model.invariants {
        let Some(m) = resolve_target_machine(model, inv) else {
            continue;
        };
        if let Some(ref never_raw) = inv.never
            && let Some((_, anchor)) = split_past_ltl_after(never_raw.as_str())
        {
            if let Some(st) = extract_state_literal(anchor) {
                let id = to_snake_case(&st);
                history_monitors
                    .entry(m.name.clone())
                    .or_default()
                    .insert(id, (st, true));
            } else {
                let trimmed = anchor.trim();
                let is_state = m.state_index.contains_key(trimmed);
                let is_event = m
                    .states
                    .iter()
                    .any(|s| s.edges.iter().any(|e| e.event == trimmed));
                if is_state || is_event {
                    let id = to_snake_case(trimmed);
                    history_monitors
                        .entry(m.name.clone())
                        .or_default()
                        .insert(id, (trimmed.to_string(), is_state));
                }
            }
        }
        if let Some(ref prec) = inv.precedes {
            let before = prec.before.as_str();
            let is_state = m.state_index.contains_key(before);
            let id = to_snake_case(before);
            history_monitors
                .entry(m.name.clone())
                .or_default()
                .insert(id, (before.to_string(), is_state));
        }
    }

    // 1. State ADT sum types (`type OrderState = Draft | Paid | Shipped`)
    for m in &model.machines {
        let type_name = format!("{}State", to_pascal_case(&m.name));
        let ctors = ctor_maps.get(&m.name);
        let variants: Vec<String> = m
            .states
            .iter()
            .map(|s| ctors.map_or_else(|| to_pascal_case(&s.name), |cm| state_ctor(cm, &s.name)))
            .collect();
        let _ = writeln!(out, "  type {type_name} = {}", variants.join(" | "));
    }
    let _ = writeln!(out);

    // 2. State variables + clocks + history monitors
    for m in &model.machines {
        let m_id = to_snake_case(&m.name);
        let type_name = format!("{}State", to_pascal_case(&m.name));
        let _ = writeln!(out, "  var {m_id}_state: {type_name}");
        let _ = writeln!(out, "  var {m_id}_clock_ms: int");
        if let Some(monitors) = history_monitors.get(&m.name) {
            for mon_id in monitors.keys() {
                let _ = writeln!(out, "  var {m_id}_seen_{mon_id}: bool");
            }
        }
    }
    let _ = writeln!(out);

    // 3. `action init`
    let _ = writeln!(out, "  action init = all {{");
    for m in &model.machines {
        let m_id = to_snake_case(&m.name);
        let init_name = m
            .states
            .get(m.initial_state)
            .map_or("", |s| s.name.as_str());
        let init_ctor = ctor_maps
            .get(&m.name)
            .map_or_else(|| to_pascal_case(init_name), |cm| state_ctor(cm, init_name));
        let _ = writeln!(out, "    {m_id}_state' = {init_ctor},");
        let _ = writeln!(out, "    {m_id}_clock_ms' = 0,");
        if let Some(monitors) = history_monitors.get(&m.name) {
            for (mon_id, (raw_name, is_state)) in monitors {
                let init_seen = *is_state && init_name == raw_name.as_str();
                let _ = writeln!(out, "    {m_id}_seen_{mon_id}' = {init_seen},");
            }
        }
    }
    let _ = writeln!(out, "  }}");
    let _ = writeln!(out);

    // 4. Transition actions for every active edge & active timer
    let mut action_names: Vec<String> = Vec::new();
    for m in &model.machines {
        let m_id = to_snake_case(&m.name);
        let ctors = ctor_maps.get(&m.name);
        let frame_others = |out: &mut String, cur_name: &str| {
            for other in &model.machines {
                if other.name == cur_name {
                    continue;
                }
                let o_id = to_snake_case(&other.name);
                let _ = writeln!(out, "    {o_id}_state' = {o_id}_state,");
                let _ = writeln!(out, "    {o_id}_clock_ms' = {o_id}_clock_ms,");
                if let Some(mons) = history_monitors.get(&other.name) {
                    for mon_id in mons.keys() {
                        let _ = writeln!(out, "    {o_id}_seen_{mon_id}' = {o_id}_seen_{mon_id},");
                    }
                }
            }
        };

        for st in &m.states {
            let from_id = to_snake_case(&st.name);
            let from_ctor =
                ctors.map_or_else(|| to_pascal_case(&st.name), |cm| state_ctor(cm, &st.name));
            for edge in &st.edges {
                if !m.is_edge_active(edge) {
                    continue;
                }
                let ev_id = to_snake_case(&edge.event);
                let act_name = format!("{m_id}_{from_id}_{ev_id}");
                let to_ctor = ctors.map_or_else(
                    || to_pascal_case(&edge.target_name),
                    |cm| state_ctor(cm, &edge.target_name),
                );
                action_names.push(act_name.clone());

                if let Some(ref g_name) = edge.guard {
                    let expr_detail = m
                        .guards
                        .get(g_name)
                        .and_then(|ga| ga.expr_source.as_deref())
                        .map_or_else(String::new, |src| format!(" (`{src}`)"));
                    let _ = writeln!(
                        out,
                        "  // Guard `{g_name}`{expr_detail} abstracted as nondeterministic in state-only Quint model"
                    );
                }
                let _ = writeln!(out, "  action {act_name} = all {{");
                let _ = writeln!(out, "    {m_id}_state == {from_ctor},");
                let _ = writeln!(out, "    {m_id}_state' = {to_ctor},");
                let _ = writeln!(out, "    {m_id}_clock_ms' = 0,");
                if let Some(mons) = history_monitors.get(&m.name) {
                    for (mon_id, (raw_name, is_state)) in mons {
                        let triggered = if *is_state {
                            edge.target_name == *raw_name
                        } else {
                            edge.event == *raw_name
                        };
                        let update = if triggered {
                            "true".to_string()
                        } else {
                            format!("{m_id}_seen_{mon_id}")
                        };
                        let _ = writeln!(out, "    {m_id}_seen_{mon_id}' = {update},");
                    }
                }
                frame_others(&mut out, &m.name);
                let _ = writeln!(out, "  }}");
                let _ = writeln!(out);
            }

            for (t_idx, timer) in st.active_timers().enumerate() {
                let act_name = format!("{m_id}_{from_id}_after_{}ms_{t_idx}", timer.delay_ms);
                let to_ctor = ctors.map_or_else(
                    || to_pascal_case(&timer.target_name),
                    |cm| state_ctor(cm, &timer.target_name),
                );
                action_names.push(act_name.clone());

                let _ = writeln!(out, "  action {act_name} = all {{");
                let _ = writeln!(out, "    {m_id}_state == {from_ctor},");
                let _ = writeln!(out, "    {m_id}_state' = {to_ctor},");
                let _ = writeln!(
                    out,
                    "    {m_id}_clock_ms' = {m_id}_clock_ms + {},",
                    timer.delay_ms
                );
                if let Some(mons) = history_monitors.get(&m.name) {
                    for (mon_id, (raw_name, is_state)) in mons {
                        let triggered = *is_state && timer.target_name == *raw_name;
                        let update = if triggered {
                            "true".to_string()
                        } else {
                            format!("{m_id}_seen_{mon_id}")
                        };
                        let _ = writeln!(out, "    {m_id}_seen_{mon_id}' = {update},");
                    }
                }
                frame_others(&mut out, &m.name);
                let _ = writeln!(out, "  }}");
                let _ = writeln!(out);
            }
        }
    }

    // 5. `action step`
    if action_names.is_empty() {
        let _ = writeln!(out, "  action step = false");
    } else {
        let _ = writeln!(out, "  action step = any {{");
        for act in &action_names {
            let _ = writeln!(out, "    {act},");
        }
        let _ = writeln!(out, "  }}");
    }
    let _ = writeln!(out);

    // 6. Compiled invariants (`val inv_...` and `temporal prop_...`)
    for inv in &model.invariants {
        let Some(m) = resolve_target_machine(model, inv) else {
            let _ = writeln!(
                out,
                "  // Invariant `{}` skipped in static Quint export (route/MCP/unmatched machine)",
                inv.id
            );
            continue;
        };
        let m_id = to_snake_case(&m.name);
        let inv_id = to_snake_case(inv.id.as_str());
        let empty_ctors = BTreeMap::new();
        let ctors = ctor_maps.get(&m.name).unwrap_or(&empty_ctors);

        if let Some(ref never_raw) = inv.never {
            if let Some((forb, anchor)) = split_past_ltl_after(never_raw.as_str()) {
                let forb_q = quint_state_expr(&m_id, ctors, forb);
                let anchor_cond = extract_state_literal(anchor)
                    .map(|st| format!("{m_id}_seen_{}", to_snake_case(&st)))
                    .or_else(|| {
                        let trimmed = anchor.trim();
                        let id = to_snake_case(trimmed);
                        history_monitors
                            .get(&m.name)
                            .is_some_and(|mons| mons.contains_key(&id))
                            .then(|| format!("{m_id}_seen_{id}"))
                    })
                    .unwrap_or_else(|| quint_state_expr(&m_id, ctors, anchor));
                let _ = writeln!(
                    out,
                    "  val inv_{inv_id} = not ({anchor_cond} and ({forb_q}))"
                );
            } else {
                let forb_q = quint_state_expr(&m_id, ctors, never_raw.as_str());
                let _ = writeln!(out, "  val inv_{inv_id} = not ({forb_q})");
            }
        }

        if let Some(ref always_raw) = inv.always {
            let expr_q = quint_state_expr(&m_id, ctors, always_raw.as_str());
            let _ = writeln!(out, "  val inv_{inv_id} = {expr_q}");
        }

        if let Some(ref prec) = inv.precedes {
            let before_id = to_snake_case(prec.before.as_str());
            if m.state_index.contains_key(prec.target.as_str()) {
                let target_ctor = state_ctor(ctors, prec.target.as_str());
                let _ = writeln!(
                    out,
                    "  val inv_{inv_id} = ({m_id}_state == {target_ctor}) implies {m_id}_seen_{before_id}"
                );
            } else {
                let _ = writeln!(
                    out,
                    "  // Invariant `{}` (`precedes` with event target `{}`) requires action-level monitor in Quint",
                    inv.id, prec.target
                );
            }
        }

        if let Some(ref ev) = inv.eventually {
            if m.state_index.contains_key(ev.trigger.as_str())
                && m.state_index.contains_key(ev.target.as_str())
            {
                let trig_ctor = state_ctor(ctors, ev.trigger.as_str());
                let targ_ctor = state_ctor(ctors, ev.target.as_str());
                let _ = writeln!(
                    out,
                    "  temporal prop_{inv_id} = always(({m_id}_state == {trig_ctor}) implies eventually({m_id}_state == {targ_ctor}))"
                );
            } else {
                let _ = writeln!(
                    out,
                    "  // Temporal invariant `{}` (`{} -> {}`) uses non-state predicate/event",
                    inv.id, ev.trigger, ev.target
                );
            }
        }
    }

    let _ = writeln!(out, "}}");
    out
}

fn extract_state_literal(expr: &str) -> Option<String> {
    let ast = parse_guard_expr(expr).ok()?;
    match ast {
        GuardExpr::Compare {
            lhs: GuardAtom::Field(p),
            op: CmpOp::Eq,
            rhs: GuardAtom::Lit(GuardVal::Str(s)),
        }
        | GuardExpr::Compare {
            lhs: GuardAtom::Lit(GuardVal::Str(s)),
            op: CmpOp::Eq,
            rhs: GuardAtom::Field(p),
        } if p.is_state() => Some(s),
        _ => None,
    }
}

fn quint_state_expr(m_id: &str, ctors: &BTreeMap<String, String>, raw: &str) -> String {
    match parse_guard_expr(raw) {
        Ok(ast) => format_quint_expr(m_id, ctors, &ast),
        Err(_) => "true".to_string(),
    }
}

fn format_quint_expr(m_id: &str, ctors: &BTreeMap<String, String>, expr: &GuardExpr) -> String {
    match expr {
        GuardExpr::BoolLit(b) => b.to_string(),
        GuardExpr::Compare { lhs, op, rhs } => {
            let op_s = match op {
                CmpOp::Eq => "==",
                CmpOp::Ne => "!=",
                CmpOp::Lt => "<",
                CmpOp::Le => "<=",
                CmpOp::Gt => ">",
                CmpOp::Ge => ">=",
            };
            let is_state_cmp = matches!(lhs, GuardAtom::Field(p) if p.is_state())
                || matches!(rhs, GuardAtom::Field(p) if p.is_state());
            format!(
                "({} {op_s} {})",
                format_quint_atom(m_id, ctors, lhs, is_state_cmp),
                format_quint_atom(m_id, ctors, rhs, is_state_cmp)
            )
        }
        GuardExpr::In {
            lhs,
            items,
            negated,
        } => {
            let is_state_lhs = matches!(lhs, GuardAtom::Field(p) if p.is_state());
            let lhs_s = format_quint_atom(m_id, ctors, lhs, is_state_lhs);
            let set_items: Vec<String> = items
                .iter()
                .map(|v| {
                    if is_state_lhs && let GuardVal::Str(s) = v {
                        state_ctor(ctors, s)
                    } else {
                        format_quint_val(v)
                    }
                })
                .collect();
            let base = format!("Set({}).contains({lhs_s})", set_items.join(", "));
            if *negated {
                format!("not ({base})")
            } else {
                base
            }
        }
        GuardExpr::Defined { .. } | GuardExpr::Truthy(_) => "true".to_string(),
        GuardExpr::Not(inner) => format!("not ({})", format_quint_expr(m_id, ctors, inner)),
        GuardExpr::And(a, b) => format!(
            "({} and {})",
            format_quint_expr(m_id, ctors, a),
            format_quint_expr(m_id, ctors, b)
        ),
        GuardExpr::Or(a, b) => format!(
            "({} or {})",
            format_quint_expr(m_id, ctors, a),
            format_quint_expr(m_id, ctors, b)
        ),
    }
}

fn format_quint_atom(
    m_id: &str,
    ctors: &BTreeMap<String, String>,
    atom: &GuardAtom,
    as_state_ctor: bool,
) -> String {
    match atom {
        GuardAtom::Field(p) if p.is_state() => format!("{m_id}_state"),
        GuardAtom::Field(p) => to_snake_case(&p.display_dotted()),
        GuardAtom::Lit(GuardVal::Str(s)) if as_state_ctor => state_ctor(ctors, s),
        GuardAtom::Lit(v) => format_quint_val(v),
    }
}

fn format_quint_val(val: &GuardVal) -> String {
    match val {
        GuardVal::Int(n) => n.to_string(),
        GuardVal::Float(f) => f.0.to_string(),
        GuardVal::Str(s) => format!("\"{}\"", escape_quint_str(s)),
        GuardVal::Bool(b) => b.to_string(),
        GuardVal::Null => "\"null\"".to_string(),
    }
}

fn escape_quint_str(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}

fn to_snake_case(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_sep = true;
    for ch in s.chars() {
        if ch.is_ascii_alphanumeric() {
            if ch.is_ascii_uppercase() && !prev_sep {
                out.push('_');
            }
            out.push(ch.to_ascii_lowercase());
            prev_sep = false;
        } else if !prev_sep {
            out.push('_');
            prev_sep = true;
        }
    }
    let trimmed = out.trim_matches('_').to_string();
    if trimmed.is_empty() {
        "m".to_string()
    } else if trimmed.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        format!("m_{trimmed}")
    } else {
        trimmed
    }
}

fn to_pascal_case(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut capitalize = true;
    for ch in s.chars() {
        if ch.is_ascii_alphanumeric() {
            if capitalize {
                out.push(ch.to_ascii_uppercase());
                capitalize = false;
            } else {
                out.push(ch.to_ascii_lowercase());
            }
        } else {
            capitalize = true;
        }
    }
    if out.is_empty() {
        "Machine".to_string()
    } else {
        out
    }
}
