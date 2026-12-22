//! Strict parser and three-valued evaluator for route/MCP trace predicates.
//!
//! Evaluation returns `None` when the event does not carry the field a
//! comparison talks about, so a rule about `state` is not decided by a health
//! check that has none.

use std::collections::BTreeSet;

use serde_json::Value;

use super::{TraceEvent, TraceProtocol, path_matches_pattern};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum CmpOp {
    Eq,
    Ne,
    Ge,
    Le,
    Gt,
    Lt,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Literal {
    Quoted(String),
    Bare(String),
}

impl Literal {
    fn as_str(&self) -> &str {
        match self {
            Self::Quoted(s) | Self::Bare(s) => s.as_str(),
        }
    }

    fn is_null(&self) -> bool {
        matches!(self, Self::Bare(s) if matches!(s.as_str(), "null" | "none" | "None"))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum TraceExpr {
    Compare {
        field: String,
        op: CmpOp,
        rhs: Literal,
    },
    In {
        field: String,
        items: Vec<Literal>,
        negated: bool,
    },
    Defined {
        field: String,
        negated: bool,
    },
    Route {
        method: String,
        pattern: String,
    },
    Name(String),
    Not(Box<TraceExpr>),
    And(Box<TraceExpr>, Box<TraceExpr>),
    Or(Box<TraceExpr>, Box<TraceExpr>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Token {
    LParen,
    RParen,
    LBracket,
    RBracket,
    Comma,
    Or,
    And,
    Not,
    In,
    Is,
    Op(CmpOp),
    Quoted(String),
    Word(String),
}

fn tokenize(input: &str) -> Result<Vec<Token>, String> {
    let chars: Vec<char> = input.chars().collect();
    let mut tokens = Vec::new();
    let mut i = 0usize;

    while let Some(&ch) = chars.get(i) {
        let next = chars.get(i + 1).copied();
        let (token, width) = match (ch, next) {
            (c, _) if c.is_whitespace() => {
                i += 1;
                continue;
            }
            ('(', _) => (Token::LParen, 1),
            (')', _) => (Token::RParen, 1),
            ('[', _) => (Token::LBracket, 1),
            (']', _) => (Token::RBracket, 1),
            (',', _) => (Token::Comma, 1),
            ('|', Some('|')) => (Token::Or, 2),
            ('&', Some('&')) => (Token::And, 2),
            ('=', Some('=')) => (Token::Op(CmpOp::Eq), 2),
            ('!', Some('=')) => (Token::Op(CmpOp::Ne), 2),
            ('>', Some('=')) => (Token::Op(CmpOp::Ge), 2),
            ('<', Some('=')) => (Token::Op(CmpOp::Le), 2),
            ('>', _) => (Token::Op(CmpOp::Gt), 1),
            ('<', _) => (Token::Op(CmpOp::Lt), 1),
            ('!', _) => (Token::Not, 1),
            ('=', _) => return Err("`=` is not an operator, write `==`".to_string()),
            ('|' | '&', _) => return Err(format!("`{ch}` is not an operator, write `{ch}{ch}`")),
            ('"' | '\'', _) => {
                let (text, end) = read_quoted(&chars, i + 1, ch)?;
                tokens.push(Token::Quoted(text));
                i = end;
                continue;
            }
            _ => {
                let (word, end) = read_word(&chars, i)?;
                tokens.push(match word.as_str() {
                    "and" => Token::And,
                    "or" => Token::Or,
                    "not" => Token::Not,
                    "in" => Token::In,
                    "is" => Token::Is,
                    _ => Token::Word(word),
                });
                i = end;
                continue;
            }
        };
        tokens.push(token);
        i += width;
    }
    Ok(tokens)
}

fn read_quoted(chars: &[char], mut i: usize, quote: char) -> Result<(String, usize), String> {
    let mut text = String::new();
    while let Some(&c) = chars.get(i) {
        if c == quote {
            return Ok((text, i + 1));
        }
        if c == '\\'
            && let Some(&escaped) = chars.get(i + 1)
        {
            text.push(match escaped {
                'n' => '\n',
                't' => '\t',
                'r' => '\r',
                other => other,
            });
            i += 2;
            continue;
        }
        text.push(c);
        i += 1;
    }
    Err(format!("unterminated string `{quote}{text}`"))
}

fn read_word(chars: &[char], mut i: usize) -> Result<(String, usize), String> {
    let mut word = String::new();
    while let Some(&c) = chars.get(i) {
        let next = chars.get(i + 1).copied();
        if c.is_whitespace()
            || matches!(
                c,
                '(' | ')' | '[' | ']' | ',' | '"' | '\'' | '!' | '>' | '<'
            )
            || matches!(
                (c, next),
                ('|', Some('|')) | ('&', Some('&')) | ('=', Some('='))
            )
        {
            break;
        }
        if c == '=' {
            return Err(format!("`=` after `{word}` is not an operator, write `==`"));
        }
        word.push(c);
        i += 1;
    }
    Ok((word, i))
}

struct Parser {
    tokens: Vec<Token>,
    pos: usize,
}

impl Parser {
    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.pos)
    }

    fn eat(&mut self, token: &Token) -> bool {
        let hit = self.peek() == Some(token);
        if hit {
            self.pos += 1;
        }
        hit
    }

    fn next(&mut self) -> Option<Token> {
        let token = self.tokens.get(self.pos).cloned();
        self.pos += 1;
        token
    }

    fn or(&mut self) -> Result<TraceExpr, String> {
        let mut lhs = self.and()?;
        while self.eat(&Token::Or) {
            lhs = TraceExpr::Or(Box::new(lhs), Box::new(self.and()?));
        }
        Ok(lhs)
    }

    fn and(&mut self) -> Result<TraceExpr, String> {
        let mut lhs = self.unary()?;
        while self.eat(&Token::And) {
            lhs = TraceExpr::And(Box::new(lhs), Box::new(self.unary()?));
        }
        Ok(lhs)
    }

    fn unary(&mut self) -> Result<TraceExpr, String> {
        if self.eat(&Token::Not) {
            return Ok(TraceExpr::Not(Box::new(self.unary()?)));
        }
        self.primary()
    }

    fn primary(&mut self) -> Result<TraceExpr, String> {
        match self.next() {
            Some(Token::LParen) => {
                let inner = self.or()?;
                if self.eat(&Token::RParen) {
                    Ok(inner)
                } else {
                    Err("missing `)`".to_string())
                }
            }
            Some(Token::Word(word)) => self.after_word(word),
            Some(Token::Quoted(name)) => Ok(TraceExpr::Name(name)),
            Some(other) => Err(format!("unexpected `{other:?}`")),
            None => Err("expression ends too early".to_string()),
        }
    }

    fn after_word(&mut self, word: String) -> Result<TraceExpr, String> {
        match self.peek().cloned() {
            Some(Token::Op(op)) => {
                self.pos += 1;
                let rhs = self.literal()?;
                Ok(TraceExpr::Compare {
                    field: word,
                    op,
                    rhs,
                })
            }
            Some(Token::In) => {
                self.pos += 1;
                self.list(word, false)
            }
            Some(Token::Not) if self.tokens.get(self.pos + 1) == Some(&Token::In) => {
                self.pos += 2;
                self.list(word, true)
            }
            Some(Token::Is) => {
                self.pos += 1;
                let negated = self.eat(&Token::Not);
                match self.next() {
                    Some(Token::Word(test)) if test == "defined" => Ok(TraceExpr::Defined {
                        field: word,
                        negated,
                    }),
                    Some(Token::Word(test)) if test == "undefined" => Ok(TraceExpr::Defined {
                        field: word,
                        negated: !negated,
                    }),
                    _ => Err("`is` must be followed by `defined` or `undefined`".to_string()),
                }
            }
            Some(Token::Word(pattern)) if is_http_method(&word) => {
                if !pattern.starts_with('/') && pattern != "*" {
                    return Err(format!(
                        "route `{word} {pattern}` needs a path starting with `/`"
                    ));
                }
                self.pos += 1;
                Ok(TraceExpr::Route {
                    method: word,
                    pattern,
                })
            }
            _ => Ok(TraceExpr::Name(word)),
        }
    }

    fn literal(&mut self) -> Result<Literal, String> {
        match self.next() {
            Some(Token::Quoted(s)) => Ok(Literal::Quoted(s)),
            Some(Token::Word(w)) => Ok(Literal::Bare(w)),
            _ => Err("comparison needs a literal on its right".to_string()),
        }
    }

    fn list(&mut self, field: String, negated: bool) -> Result<TraceExpr, String> {
        if !self.eat(&Token::LBracket) {
            return Err("`in` needs a `[...]` list".to_string());
        }
        let mut items = Vec::new();
        while !self.eat(&Token::RBracket) {
            if !items.is_empty() && !self.eat(&Token::Comma) {
                return Err("list items need a `,` between them".to_string());
            }
            items.push(self.literal()?);
        }
        if items.is_empty() {
            return Err("`in []` can never match".to_string());
        }
        Ok(TraceExpr::In {
            field,
            items,
            negated,
        })
    }
}

fn is_http_method(word: &str) -> bool {
    matches!(
        word.to_ascii_uppercase().as_str(),
        "GET" | "POST" | "PUT" | "PATCH" | "DELETE" | "HEAD" | "OPTIONS"
    )
}

pub(super) fn parse(input: &str) -> Result<TraceExpr, String> {
    let mut parser = Parser {
        tokens: tokenize(input)?,
        pos: 0,
    };
    if parser.tokens.is_empty() {
        return Err("empty expression".to_string());
    }
    let expr = parser.or()?;
    match parser.peek() {
        None => Ok(expr),
        Some(extra) => Err(format!(
            "unexpected `{extra:?}` after a complete expression"
        )),
    }
}

impl TraceExpr {
    pub(super) fn eval(&self, ev: &TraceEvent) -> Option<bool> {
        match self {
            Self::Compare { field, op, rhs } => match resolve_field(field, ev) {
                Some(value) => Some(compare(&value, *op, rhs)),
                None if rhs.is_null() && *op == CmpOp::Eq => Some(true),
                None if rhs.is_null() => Some(false),
                None => None,
            },
            Self::In {
                field,
                items,
                negated,
            } => {
                let hit = match resolve_field(field, ev) {
                    Some(value) => items.iter().any(|lit| value_matches(&value, lit)),
                    None if items.iter().any(Literal::is_null) => true,
                    None => return None,
                };
                Some(hit != *negated)
            }
            Self::Defined { field, negated } => {
                let defined = resolve_field(field, ev).is_some_and(|v| !v.is_null());
                Some(defined != *negated)
            }
            Self::Route { method, pattern } => Some(
                ev.method.eq_ignore_ascii_case(method)
                    && (pattern == "*" || path_matches_pattern(&ev.path, pattern)),
            ),
            Self::Name(name) => Some(name_matches(name, ev)),
            Self::Not(inner) => inner.eval(ev).map(|b| !b),
            Self::And(a, b) => match (a.eval(ev), b.eval(ev)) {
                (Some(false), _) | (_, Some(false)) => Some(false),
                (Some(true), Some(true)) => Some(true),
                _ => None,
            },
            Self::Or(a, b) => match (a.eval(ev), b.eval(ev)) {
                (Some(true), _) | (_, Some(true)) => Some(true),
                (Some(false), Some(false)) => Some(false),
                _ => None,
            },
        }
    }

    pub(super) fn visit<'a>(&'a self, f: &mut impl FnMut(&'a Self)) {
        f(self);
        match self {
            Self::Not(inner) => inner.visit(f),
            Self::And(a, b) | Self::Or(a, b) => {
                a.visit(f);
                b.visit(f);
            }
            Self::Compare { .. }
            | Self::In { .. }
            | Self::Defined { .. }
            | Self::Route { .. }
            | Self::Name(_) => {}
        }
    }
}

/// What a trace and its registry say about the names a predicate may use.
pub(super) struct Vocabulary {
    tools_seen: BTreeSet<String>,
    /// `None` when nothing listed the server's tools completely.
    tool_catalog: Option<BTreeSet<String>>,
    has_mcp: bool,
}

/// Verdict on the names one expression uses.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum NameCheck {
    Known,
    /// The name could be right, but nothing in the inputs can confirm it.
    Unconfirmed(String),
    Unknown(String),
}

impl Vocabulary {
    pub(super) fn new(events: &[TraceEvent], declared_tools: Option<BTreeSet<String>>) -> Self {
        let mut tool_catalog = declared_tools;
        let mut listed = BTreeSet::new();
        let mut complete = false;
        for ev in events {
            if ev.mcp_method.as_deref() != Some("tools/list") {
                continue;
            }
            let Some(result) = ev.resp_json.as_ref().and_then(|v| v.get("result")) else {
                continue;
            };
            let Some(tools) = result.get("tools").and_then(Value::as_array) else {
                continue;
            };
            listed.extend(
                tools
                    .iter()
                    .filter_map(|t| t.get("name").and_then(Value::as_str))
                    .map(str::to_string),
            );
            complete |= result.get("nextCursor").and_then(Value::as_str).is_none();
        }
        if complete {
            tool_catalog.get_or_insert_default().extend(listed);
        }
        Self {
            tools_seen: events.iter().filter_map(|e| e.tool_name.clone()).collect(),
            tool_catalog,
            has_mcp: events.iter().any(|e| e.protocol == TraceProtocol::Mcp),
        }
    }

    pub(super) fn check(&self, expr: &TraceExpr, events: &[TraceEvent], mcp: bool) -> NameCheck {
        let mut verdict = NameCheck::Known;
        expr.visit(&mut |node| {
            if matches!(verdict, NameCheck::Unknown(_)) {
                return;
            }
            let found = match node {
                TraceExpr::Name(name) => self.check_name(name, events, mcp),
                TraceExpr::Compare { field, rhs, .. } if !rhs.is_null() => {
                    check_field(field, events)
                }
                TraceExpr::In { field, items, .. } if !items.iter().any(Literal::is_null) => {
                    check_field(field, events)
                }
                _ => NameCheck::Known,
            };
            if found != NameCheck::Known {
                verdict = found;
            }
        });
        verdict
    }

    fn check_name(&self, name: &str, events: &[TraceEvent], mcp: bool) -> NameCheck {
        if name == "*" || name.eq_ignore_ascii_case("any") {
            return NameCheck::Known;
        }
        if name.chars().all(|c| c.is_ascii_digit()) {
            return match name.parse::<u16>() {
                Ok(100..=599) => NameCheck::Known,
                _ => NameCheck::Unknown(format!("`{name}` is not an HTTP status code")),
            };
        }
        if let Some((method, tool)) = name.split_once(':') {
            if matches!(method, "tools/call" | "tool") {
                return self.check_tool(tool.trim());
            }
            return check_mcp_method(method, events);
        }
        if name.contains('/') || matches!(name, "initialize" | "ping") {
            return check_mcp_method(name, events);
        }
        if self.tools_seen.contains(name) || check_field(name, events) == NameCheck::Known {
            return NameCheck::Known;
        }
        if mcp || self.has_mcp {
            return self.check_tool(name);
        }
        NameCheck::Unknown(format!(
            "`{name}` is no tool, MCP method, status code or field in this trace, and no `machine:` declares it"
        ))
    }

    fn check_tool(&self, tool: &str) -> NameCheck {
        if self.tools_seen.contains(tool) {
            return NameCheck::Known;
        }
        match &self.tool_catalog {
            Some(catalog) if catalog.contains(tool) => NameCheck::Known,
            Some(_) => NameCheck::Unknown(format!("no MCP tool is called `{tool}`")),
            None => NameCheck::Unconfirmed(format!(
                "tool `{tool}` never appears in the trace and no tool catalogue says whether it exists"
            )),
        }
    }
}

const RESERVED_FIELDS: [&str; 13] = [
    "status",
    "http.status",
    "method",
    "http.method",
    "path",
    "http.path",
    "origin",
    "session",
    "session_id",
    "mcp.method",
    "mcp_method",
    "mcp.tool",
    "state",
];

const FIELD_PREFIXES: [&str; 6] = ["req.", "resp.", "body.", "body_json.", "query.", "headers."];

fn check_field(field: &str, events: &[TraceEvent]) -> NameCheck {
    if RESERVED_FIELDS.contains(&field)
        || matches!(field, "tool" | "tool_name")
        || FIELD_PREFIXES.iter().any(|p| field.starts_with(p))
        || events.iter().any(|ev| resolve_field(field, ev).is_some())
    {
        return NameCheck::Known;
    }
    NameCheck::Unknown(format!(
        "no message in this trace has a field `{field}` (write `resp.{field}` or `req.{field}` if it is real but absent here)"
    ))
}

const MCP_METHODS: [&str; 31] = [
    "initialize",
    "ping",
    "tools/list",
    "tools/call",
    "resources/list",
    "resources/read",
    "resources/templates/list",
    "resources/subscribe",
    "resources/unsubscribe",
    "prompts/list",
    "prompts/get",
    "completion/complete",
    "logging/setLevel",
    "elicitation/create",
    "sampling/createMessage",
    "roots/list",
    "tasks/get",
    "tasks/result",
    "tasks/list",
    "tasks/cancel",
    "notifications/initialized",
    "notifications/cancelled",
    "notifications/progress",
    "notifications/message",
    "notifications/resources/list_changed",
    "notifications/resources/updated",
    "notifications/tools/list_changed",
    "notifications/prompts/list_changed",
    "notifications/roots/list_changed",
    "notifications/elicitation/complete",
    "notifications/tasks/status",
];

fn check_mcp_method(method: &str, events: &[TraceEvent]) -> NameCheck {
    if MCP_METHODS.contains(&method)
        || events
            .iter()
            .any(|e| e.mcp_method.as_deref() == Some(method))
    {
        NameCheck::Known
    } else {
        NameCheck::Unknown(format!("`{method}` is not an MCP method"))
    }
}

fn name_matches(name: &str, ev: &TraceEvent) -> bool {
    if let Some((left, right)) = name.split_once(':') {
        let (left, right) = (left.trim(), right.trim());
        if left == "tools/call" || left == "tool" {
            return ev.tool_name.as_deref() == Some(right);
        }
        if ev.mcp_method.as_deref() != Some(left) {
            return false;
        }
        let action = |root: Option<&Value>, under: &str| {
            root.and_then(|v| {
                v.get(under)
                    .and_then(|r| r.get("action"))
                    .or_else(|| v.get("action"))
            })
            .and_then(Value::as_str)
                == Some(right)
        };
        return action(ev.resp_json.as_ref(), "result")
            || action(ev.req_json.as_ref(), "params")
            || ev.tool_name.as_deref() == Some(right);
    }
    if ev.tool_name.as_deref() == Some(name) || ev.mcp_method.as_deref() == Some(name) {
        return true;
    }
    if let Ok(code) = name.parse::<u16>() {
        return ev.status == code;
    }
    if name == "*" || name.eq_ignore_ascii_case("any") {
        return true;
    }
    matches!(resolve_field(name, ev), Some(Value::Bool(true)))
}

fn compare(value: &Value, op: CmpOp, rhs: &Literal) -> bool {
    match op {
        CmpOp::Eq => return value_matches(value, rhs),
        CmpOp::Ne => return !value_matches(value, rhs),
        CmpOp::Ge | CmpOp::Le | CmpOp::Gt | CmpOp::Lt => {}
    }
    let (Some(left), Ok(right)) = (value_to_f64(value), rhs.as_str().parse::<f64>()) else {
        return false;
    };
    match op {
        CmpOp::Ge => left >= right,
        CmpOp::Le => left <= right,
        CmpOp::Gt => left > right,
        CmpOp::Lt => left < right,
        CmpOp::Eq | CmpOp::Ne => false,
    }
}

pub(super) fn resolve_field(path: &str, ev: &TraceEvent) -> Option<Value> {
    match path {
        "status" | "http.status" => return Some(Value::from(ev.status)),
        "method" | "http.method" => return Some(Value::String(ev.method.clone())),
        "path" | "http.path" => return Some(Value::String(ev.path.clone())),
        "origin" => return Some(Value::String(ev.origin.clone())),
        "session" | "session_id" => return ev.session_id.clone().map(Value::String),
        "mcp.method" | "mcp_method" => return ev.mcp_method.clone().map(Value::String),
        "mcp.tool" | "tool" | "tool_name" => return ev.tool_name.clone().map(Value::String),
        "state" => {
            return lookup(ev.resp_json.as_ref(), "state")
                .or_else(|| lookup(ev.resp_json.as_ref(), "status"))
                .or_else(|| lookup(ev.req_json.as_ref(), "state"))
                .or_else(|| lookup(ev.req_json.as_ref(), "status"));
        }
        _ => {}
    }
    if let Some(rest) = path
        .strip_prefix("req.")
        .or_else(|| path.strip_prefix("body_json."))
    {
        return lookup(ev.req_json.as_ref(), rest);
    }
    if let Some(rest) = path.strip_prefix("resp.") {
        return lookup(ev.resp_json.as_ref(), rest);
    }
    if let Some(rest) = path.strip_prefix("query.") {
        return ev.query_param(rest).map(Value::String);
    }
    if let Some(rest) = path.strip_prefix("headers.") {
        return ev.req_header(rest).map(|v| Value::String(v.to_string()));
    }
    let rest = path.strip_prefix("body.").unwrap_or(path);
    lookup(ev.resp_json.as_ref(), rest).or_else(|| lookup(ev.req_json.as_ref(), rest))
}

pub(super) fn lookup(root: Option<&Value>, dotted: &str) -> Option<Value> {
    let mut cur = root?;
    for part in dotted.split('.') {
        cur = match cur {
            Value::Object(map) => map.get(part)?,
            Value::Array(items) => items.get(part.parse::<usize>().ok()?)?,
            _ => return None,
        };
    }
    Some(cur.clone())
}

fn value_matches(value: &Value, lit: &Literal) -> bool {
    let text = lit.as_str();
    match value {
        Value::String(s) => s == text,
        Value::Bool(b) => {
            matches!(lit, Literal::Bare(_)) && text == if *b { "true" } else { "false" }
        }
        Value::Null => lit.is_null(),
        Value::Number(n) => {
            if let (Some(l), Ok(r)) = (n.as_i64(), text.parse::<i64>()) {
                return l == r;
            }
            if let (Some(l), Ok(r)) = (n.as_u64(), text.parse::<u64>()) {
                return l == r;
            }
            if let (Some(l), Ok(r)) = (n.as_f64(), text.parse::<f64>()) {
                return (l - r).abs() <= f64::EPSILON;
            }
            n.to_string() == text
        }
        Value::Array(_) | Value::Object(_) => {
            serde_json::from_str::<Value>(text).is_ok_and(|parsed| parsed == *value)
        }
    }
}

fn value_to_f64(value: &Value) -> Option<f64> {
    match value {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => s.parse::<f64>().ok(),
        _ => None,
    }
}
