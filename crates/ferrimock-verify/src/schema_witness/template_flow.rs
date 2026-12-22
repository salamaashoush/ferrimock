//! Tracks request data through a template into JSON output.
//!
//! The template is interpreted abstractly: every point carries the set of JSON
//! lexer states it can be reached in, and every variable the request data that
//! may have flowed into it. An interpolation is safe when its value cannot leave
//! the string or scalar it is written into. Anything else is tried on hostile
//! values, and reported as undecided when none of them breaks the output.

use std::collections::{BTreeMap, BTreeSet};

use ferrimock::template::render_template;
use ferrimock::types::{MockDefinition, RequestContext, UrlPattern};
use http::Method;
use serde_json::{Map as JsonMap, Value as JsonValue};

use super::template_expr::{Env, Kind, Source, Value, evaluate};
use super::{ContractProofOutput, unchecked, violated};
use crate::evidence::Proof;
use crate::sfa::{OptionSfa, RegAst, Sfa, extract_named_capture_patterns};
use crate::verdict::{CheckCategory, ConcreteRequest, Counterexample, DiagnosticSeverity};

const MAX_CONTEXTS: usize = 12;

#[derive(Debug, Clone)]
enum Node {
    Text(String),
    Expr(String),
    If {
        branches: Vec<Vec<Node>>,
        exhaustive: bool,
    },
    For {
        names: Vec<String>,
        iterable: String,
        body: Vec<Node>,
        otherwise: Vec<Node>,
    },
    Set {
        name: String,
        value: String,
    },
    /// A tag whose effect on the output is not modelled.
    Unknown(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Lexer {
    Outside,
    InString,
    Escape,
}

type States = BTreeSet<Lexer>;

fn advance(states: &States, text: &str) -> States {
    states
        .iter()
        .map(|state| {
            text.chars().fold(*state, |state, ch| match (state, ch) {
                (Lexer::Outside, '"') | (Lexer::Escape, _) => Lexer::InString,
                (Lexer::InString, '"') => Lexer::Outside,
                (Lexer::InString, '\\') => Lexer::Escape,
                (state, _) => state,
            })
        })
        .collect()
}

/// End of the tag body starting at `from`, skipping string literals.
fn tag_end(source: &str, from: usize, close: &str) -> Option<usize> {
    let rest = source.get(from..)?;
    let mut quote = None;
    for (at, ch) in rest.char_indices() {
        if let Some(open) = quote {
            if ch == open {
                quote = None;
            }
        } else if matches!(ch, '"' | '\'' | '`') {
            quote = Some(ch);
        } else if rest.get(at..).is_some_and(|r| r.starts_with(close)) {
            return Some(from + at);
        }
    }
    None
}

struct Parser<'a> {
    source: &'a str,
    at: usize,
}

impl<'a> Parser<'a> {
    fn trimmed(body: &'a str) -> &'a str {
        let body = body.strip_prefix('-').unwrap_or(body);
        body.strip_suffix('-').unwrap_or(body).trim()
    }

    /// Parse until one of `stops`, returning the tag that stopped it.
    fn nodes(&mut self, stops: &[&str]) -> Option<(Vec<Node>, String)> {
        let mut out = Vec::new();
        loop {
            let rest = self.source.get(self.at..)?;
            let Some(open) = ["{{", "{%", "{#"]
                .iter()
                .filter_map(|tag| rest.find(tag))
                .min()
            else {
                out.push(Node::Text(rest.to_string()));
                self.at = self.source.len();
                return stops.is_empty().then_some((out, String::new()));
            };
            out.push(Node::Text(rest.get(..open)?.to_string()));
            let start = self.at + open;
            let body_at = start + 2;
            match self.source.get(start..body_at)? {
                "{#" => {
                    let end = self.source.get(body_at..)?.find("#}")?;
                    self.at = body_at + end + 2;
                }
                "{{" => {
                    let end = tag_end(self.source, body_at, "}}")?;
                    let body = Self::trimmed(self.source.get(body_at..end)?);
                    out.push(Node::Expr(body.to_string()));
                    self.at = end + 2;
                }
                _ => {
                    let end = tag_end(self.source, body_at, "%}")?;
                    let body = Self::trimmed(self.source.get(body_at..end)?);
                    self.at = end + 2;
                    let word = body.split_whitespace().next().unwrap_or("");
                    if stops.contains(&word) {
                        return Some((out, body.to_string()));
                    }
                    out.push(self.tag(word, body)?);
                }
            }
        }
    }

    fn tag(&mut self, word: &str, body: &str) -> Option<Node> {
        let argument = body.strip_prefix(word).unwrap_or("").trim();
        match word {
            "if" => {
                let mut branches = Vec::new();
                let mut exhaustive = false;
                loop {
                    let (branch, stop) = self.nodes(&["elif", "else", "endif"])?;
                    branches.push(branch);
                    if stop.starts_with("endif") {
                        return Some(Node::If {
                            branches,
                            exhaustive,
                        });
                    }
                    exhaustive |= stop.starts_with("else");
                }
            }
            "for" => {
                let (names, iterable) = argument.split_once(" in ")?;
                let (body, stop) = self.nodes(&["else", "endfor"])?;
                let otherwise = if stop.starts_with("else") {
                    self.nodes(&["endfor"])?.0
                } else {
                    Vec::new()
                };
                Some(Node::For {
                    names: names.split(',').map(|n| n.trim().to_string()).collect(),
                    iterable: iterable.to_string(),
                    body,
                    otherwise,
                })
            }
            "set" | "set_global" => {
                if let Some((name, value)) = argument.split_once('=') {
                    return Some(Node::Set {
                        name: name.trim().to_string(),
                        value: value.trim().to_string(),
                    });
                }
                self.nodes(&["endset", "endset_global"])?;
                Some(Node::Unknown(word.to_string()))
            }
            "raw" => {
                let rest = self.source.get(self.at..)?;
                let end = rest.find("{% endraw").or_else(|| rest.find("{%- endraw"))?;
                let text = rest.get(..end)?.to_string();
                self.at = tag_end(self.source, self.at + end + 2, "%}")? + 2;
                Some(Node::Text(text))
            }
            _ => Some(Node::Unknown(word.to_string())),
        }
    }
}

fn parse(source: &str) -> Option<Vec<Node>> {
    Parser { source, at: 0 }.nodes(&[]).map(|(nodes, _)| nodes)
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Token {
    Ident(String),
    Text(String),
    Symbol(char),
}

fn tokenize(expr: &str) -> Vec<Token> {
    let mut out = Vec::new();
    let mut chars = expr.chars().peekable();
    while let Some(ch) = chars.next() {
        if matches!(ch, '"' | '\'' | '`') {
            let mut text = String::new();
            for inner in chars.by_ref() {
                if inner == ch {
                    break;
                }
                text.push(inner);
            }
            out.push(Token::Text(text));
        } else if ch.is_alphanumeric() || ch == '_' {
            let mut name = String::from(ch);
            while let Some(next) = chars.next_if(|c| c.is_alphanumeric() || *c == '_') {
                name.push(next);
            }
            out.push(Token::Ident(name));
        } else if !ch.is_whitespace() {
            out.push(Token::Symbol(ch));
        }
    }
    out
}

/// Member names after a root variable, and whether they were all literal.
fn members(tokens: &[Token]) -> (Vec<String>, bool) {
    let mut path = Vec::new();
    let mut rest = tokens;
    loop {
        match rest {
            [Token::Symbol('.'), Token::Ident(name), tail @ ..] => {
                path.push(name.clone());
                rest = tail;
            }
            [
                Token::Symbol('['),
                Token::Text(name) | Token::Ident(name),
                Token::Symbol(']'),
                tail @ ..,
            ] => {
                let literal = matches!(rest.get(1), Some(Token::Text(_)))
                    || name.chars().all(|c| c.is_ascii_digit());
                if !literal {
                    return (path, false);
                }
                path.push(name.clone());
                rest = tail;
            }
            [Token::Symbol('['), ..] => return (path, false),
            _ => return (path, true),
        }
    }
}

#[derive(Debug, Clone)]
struct Sink {
    expr: String,
    value: Value,
    state: Lexer,
}

#[derive(Default)]
struct Analysis {
    safe: BTreeSet<String>,
    suspects: Vec<Sink>,
    unknown: BTreeSet<String>,
}

struct Interpreter<'a> {
    captures: &'a BTreeMap<String, String>,
    /// Values the mock's own query matchers let through.
    query: BTreeMap<String, Sfa>,
    /// Paths the mock answers, when its patterns limit them.
    paths: Option<Sfa>,
    max_states: usize,
    out: Analysis,
}

impl Interpreter<'_> {
    fn run(&mut self, nodes: &[Node], mut states: States, env: &mut Env) -> States {
        for node in nodes {
            match node {
                Node::Text(text) => states = advance(&states, text),
                Node::Expr(expr) => {
                    let value = evaluate(expr, env);
                    self.sink(expr, &value, &states);
                }
                Node::Set { name, value } => {
                    let value = evaluate(value, env);
                    env.insert(name.clone(), value);
                }
                Node::Unknown(tag) => {
                    self.out.unknown.insert(tag.clone());
                }
                Node::If {
                    branches,
                    exhaustive,
                } => {
                    let mut after = if *exhaustive {
                        States::new()
                    } else {
                        states.clone()
                    };
                    let mut joined = if *exhaustive { None } else { Some(env.clone()) };
                    for branch in branches {
                        let mut inner = env.clone();
                        after.extend(self.run(branch, states.clone(), &mut inner));
                        joined = Some(match joined {
                            Some(known) => join(known, &inner),
                            None => inner,
                        });
                    }
                    states = after;
                    if let Some(joined) = joined {
                        *env = joined;
                    }
                }
                Node::For {
                    names,
                    iterable,
                    body,
                    otherwise,
                } => {
                    let item = evaluate(iterable, env).element();
                    let mut reached = states.clone();
                    // The state set has three members and joined values only
                    // grow, so a few rounds reach the fixpoint.
                    for _ in 0..4 {
                        let mut inner = env.clone();
                        for name in names {
                            inner.insert(name.clone(), item.clone());
                        }
                        reached.extend(self.run(body, reached.clone(), &mut inner));
                        for name in names {
                            inner.remove(name);
                        }
                        *env = join(env.clone(), &inner);
                    }
                    let mut inner = env.clone();
                    reached.extend(self.run(otherwise, states.clone(), &mut inner));
                    *env = join(env.clone(), &inner);
                    states = reached;
                }
            }
        }
        states
    }

    fn sink(&mut self, expr: &str, value: &Value, states: &States) {
        if value.sources.is_empty() {
            return;
        }
        for state in states {
            if self.is_safe(value, *state) {
                self.out.safe.insert(expr.to_string());
            } else if !self
                .out
                .suspects
                .iter()
                .any(|s| s.expr == expr && s.state == *state)
            {
                self.out.suspects.push(Sink {
                    expr: expr.to_string(),
                    value: value.clone(),
                    state: *state,
                });
            }
        }
    }

    fn is_safe(&self, value: &Value, state: Lexer) -> bool {
        if state == Lexer::Outside && value.kind.is_json() {
            return true;
        }
        let harmless = if state == Lexer::Outside {
            if !value.verbatim {
                return false;
            }
            RegAst::from_regex(r"^(?:-?(?:0|[1-9][0-9]*)(?:\.[0-9]+)?|true|false|null)$")
        } else {
            if matches!(value.kind, Kind::Json | Kind::List | Kind::Unknown) {
                return false;
            }
            RegAst::from_regex(r#"^[^"\\\x00-\x1f]*$"#)
        };
        if state != Lexer::Outside && state != Lexer::InString {
            return false;
        }
        let (Some(shown), Ok(harmless)) = (
            &value.shows,
            harmless.and_then(|h| Sfa::compile(&h, self.max_states)),
        ) else {
            return false;
        };
        shown.iter().all(|source| {
            let language = match source {
                Source::Capture(name) => self
                    .captures
                    .get(name)
                    .and_then(|regex| Sfa::from_anchored_regex(regex, self.max_states).ok())
                    .filter(|l| never_encoded(l, self.max_states)),
                Source::Path => self.paths.clone(),
                Source::Query(name) => self.query.get(name).cloned(),
                _ => None,
            };
            language.is_some_and(|l| l.is_subset_of(&harmless, self.max_states).unwrap_or(false))
        })
    }
}

fn join(a: Env, b: &Env) -> Env {
    let mut out = a;
    for (name, value) in b {
        let joined = match out.remove(name) {
            Some(known) => known.join(value),
            None => value.clone(),
        };
        out.insert(name.clone(), joined);
    }
    out
}

/// Whether a capture is read as it was matched. One that may contain `%` is
/// decoded first, and then stands for more than its pattern says.
fn never_encoded(language: &Sfa, max_states: usize) -> bool {
    Sfa::from_anchored_regex("[^%]*", max_states)
        .and_then(|plain| language.is_subset_of(&plain, max_states))
        .unwrap_or(false)
}

/// Named captures of a mock's URL patterns, with the regex each one matches.
pub(super) fn capture_patterns(mock: &MockDefinition) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    for pattern in &mock.request.url_patterns {
        if let UrlPattern::Regex(regex) = pattern {
            out.extend(extract_named_capture_patterns(regex.as_str()));
        }
    }
    out
}

/// Values each query parameter can have once `mock` has matched.
fn matched_query(mock: &MockDefinition, max_states: usize) -> BTreeMap<String, Sfa> {
    let mut out: BTreeMap<String, Sfa> = BTreeMap::new();
    for matcher in &mock.request.query_matchers {
        let Ok(allowed) = OptionSfa::from_query_pattern(&matcher.pattern, max_states) else {
            continue;
        };
        if allowed.allows_absent {
            continue;
        }
        let narrowed = match out.get(&matcher.name) {
            Some(known) => known.intersect(&allowed.present_lang, max_states).ok(),
            None => Some(allowed.present_lang),
        };
        if let Some(narrowed) = narrowed {
            out.insert(matcher.name.clone(), narrowed);
        }
    }
    out
}

/// Paths `mock` answers, whatever the query.
fn request_paths(mock: &MockDefinition, max_states: usize) -> Option<Sfa> {
    let patterns = &mock.request.url_patterns;
    let mut paths = (!patterns.is_empty()).then(Sfa::empty)?;
    for pattern in patterns {
        // A pattern that matched because of the query says nothing certain
        // about the path in front of it.
        if !pattern.matches_path_only() && !matches!(pattern, UrlPattern::Exact(_)) {
            let line = Sfa::from_url_pattern(pattern, max_states).ok()?;
            let with_query = Sfa::from_regex(r"\?", max_states).ok()?;
            if !line.intersect(&with_query, max_states).ok()?.is_empty() {
                return None;
            }
        }
        let accepted = Sfa::from_url_path_pattern(pattern, max_states).ok()?;
        paths = paths.union(&accepted, max_states).ok()?;
    }
    Some(paths)
}

fn is_json_template(mock: &MockDefinition, nodes: &[Node]) -> bool {
    fn first_text(nodes: &[Node]) -> Option<char> {
        nodes.iter().find_map(|node| match node {
            Node::Text(text) => text.trim_start().chars().next(),
            Node::If { branches, .. } => branches.iter().find_map(|b| first_text(b)),
            Node::For { body, .. } => first_text(body),
            _ => None,
        })
    }
    let content_type = mock
        .response
        .headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("content-type"))
        .map(|(_, value)| value.to_ascii_lowercase());
    match content_type {
        Some(value) => value.contains("json"),
        None => matches!(first_text(nodes), Some('{' | '[')),
    }
}

/// Names read from `root` anywhere in a template, and the string literals its
/// members are compared with.
pub(super) fn references(source: &str, root: &str) -> (BTreeSet<String>, Vec<(String, String)>) {
    let mut names = BTreeSet::new();
    let mut compared = Vec::new();
    let tokens = tokenize(&source.replace(['{', '}', '%'], " "));
    for (at, token) in tokens.iter().enumerate() {
        if *token != Token::Ident(root.to_string()) {
            continue;
        }
        let after = tokens.get(at + 1..).unwrap_or(&[]);
        let (path, literal) = members(after);
        let Some(name) = path.first().filter(|_| literal) else {
            continue;
        };
        names.insert(name.clone());
        let consumed = after
            .iter()
            .position(|t| *t == Token::Symbol('='))
            .unwrap_or(after.len());
        if consumed <= 3
            && let Some([Token::Symbol('='), Token::Symbol('='), Token::Text(text)]) =
                after.get(consumed..consumed + 3)
        {
            compared.push((name.clone(), text.clone()));
        }
    }
    (names, compared)
}

struct Replay<'a> {
    mock: &'a MockDefinition,
    source: &'a str,
    captures: &'a BTreeMap<String, String>,
    max_states: usize,
}

impl Replay<'_> {
    fn capture_language(&self, name: &str) -> Option<Sfa> {
        Sfa::from_anchored_regex(self.captures.get(name)?, self.max_states).ok()
    }

    /// How a client has to write the capture `name` for a template to read
    /// `value`, if the pattern lets it.
    fn sent_as(&self, name: &str, value: &str) -> Option<String> {
        let language = self.capture_language(name)?;
        let encoded = urlencoding::encode(value).into_owned();
        [value.to_string(), encoded]
            .into_iter()
            .filter(|sent| urlencoding::decode(sent).is_ok_and(|read| read == value))
            .find(|sent| language.accepts(sent))
    }

    /// Contexts that reach different branches, none of them hostile.
    fn contexts(&self) -> Vec<RequestContext> {
        let mut base = RequestContext::new();
        base.method = self
            .mock
            .request
            .methods
            .first()
            .map_or("GET", Method::as_str)
            .to_string();
        base.path = "/".to_string();
        base.uri = "/".to_string();
        base.vars.clone_from(&self.mock.vars);
        for name in self.captures.keys() {
            let value = self
                .capture_language(name)
                .and_then(|l| l.shortest_witness())
                .unwrap_or_else(|| "1".to_string());
            base.captures.insert(name.clone(), value);
        }
        let mut rich = base.clone();
        let (queries, compared) = references(self.source, "query");
        for name in &queries {
            rich.query.insert(name.clone(), "1".to_string());
        }
        for name in references(self.source, "headers").0 {
            rich.headers.insert(name, "1".to_string());
        }
        let fields: JsonMap<String, JsonValue> = references(self.source, "body_json")
            .0
            .into_iter()
            .map(|name| (name, "1".into()))
            .collect();
        rich.body = Some(JsonValue::Object(fields.clone()).to_string());
        rich.body_json = Some(JsonValue::Object(fields));
        let mut out = vec![rich.clone(), base];
        for (name, value) in compared {
            let mut variant = rich.clone();
            variant.query.insert(name, value);
            out.push(variant);
        }
        for name in queries {
            let mut variant = rich.clone();
            variant.query.remove(&name);
            out.push(variant);
        }
        out.truncate(MAX_CONTEXTS);
        out
    }

    fn inject(
        &self,
        context: &RequestContext,
        source: &Source,
        value: &str,
    ) -> Option<RequestContext> {
        let mut out = context.clone();
        match source {
            Source::Capture(name) => {
                out.captures
                    .insert(name.clone(), self.sent_as(name, value)?);
            }
            Source::Query(name) => {
                out.query.insert(name.clone(), value.to_string());
            }
            Source::Header(name) => {
                if value.contains(char::is_control) {
                    return None;
                }
                out.headers.insert(name.clone(), value.to_string());
            }
            Source::BodyField(path) => {
                let nested = path
                    .iter()
                    .rev()
                    .fold(JsonValue::from(value), |inner, key| {
                        JsonValue::Object(JsonMap::from_iter([(key.clone(), inner)]))
                    });
                let mut body = out.body_json.take().unwrap_or(JsonValue::Null);
                match (&mut body, nested) {
                    (JsonValue::Object(known), JsonValue::Object(added)) => known.extend(added),
                    (_, nested) => body = nested,
                }
                out.body = Some(body.to_string());
                out.body_json = Some(body);
            }
            Source::Body => {
                out.body = Some(value.to_string());
                out.body_json = None;
            }
            Source::Path => out.path = format!("/{value}"),
            Source::Uri => out.uri = format!("/{value}"),
            Source::Dynamic(root) => match *root {
                "captures" => return None,
                "query" => {
                    out.query.insert("injected".to_string(), value.to_string());
                    out.query.insert(value.to_string(), "1".to_string());
                }
                "headers" => {
                    if value.contains(char::is_control) {
                        return None;
                    }
                    out.headers
                        .insert("injected".to_string(), value.to_string());
                }
                _ => {
                    out.body_json = Some(JsonValue::Array(vec![value.into()]));
                    out.body = Some(JsonValue::Array(vec![value.into()]).to_string());
                }
            },
        }
        Some(out)
    }

    fn hostile_values(&self, sink: &Sink, source: &Source) -> Vec<String> {
        let mut out: Vec<String> = match sink.state {
            Lexer::Outside => vec!["x", "\"", "]", "nan"],
            _ => vec!["\"", "\\", "\n", "x"],
        }
        .into_iter()
        .map(str::to_string)
        .collect();
        if let Source::Capture(name) = source
            && let Some(language) = self.capture_language(name)
        {
            let breaking = if sink.state == Lexer::Outside {
                RegAst::from_regex(r"^(?:-?(?:0|[1-9][0-9]*)(?:\.[0-9]+)?|true|false|null)$")
                    .map(|harmless| RegAst::Compl(Box::new(harmless)))
                    .and_then(|r| Sfa::compile(&r, self.max_states))
            } else {
                Sfa::from_regex(r#"["\\\x00-\x1f]"#, self.max_states)
            };
            out.extend(
                breaking
                    .and_then(|b| language.intersect(&b, self.max_states))
                    .ok()
                    .and_then(|b| b.shortest_witness()),
            );
        }
        out
    }

    /// A value of one source that turns valid JSON output into invalid JSON.
    fn break_output(&self, sink: &Sink) -> Option<(Source, String, String)> {
        let is_json = |text: &str| serde_json::from_str::<JsonValue>(text).is_ok();
        for context in self.contexts() {
            for source in &sink.value.sources {
                // `"{{ x | json_encode }}"` is broken whatever the value is.
                let always = sink.value.kind == Kind::Json && sink.state == Lexer::InString;
                let healthy = self
                    .inject(&context, source, "1")
                    .or_else(|| Some(context.clone()))
                    .and_then(|c| render_template(self.source, &c).ok())
                    .is_some_and(|text| is_json(&text));
                if !healthy && !always {
                    continue;
                }
                for value in self.hostile_values(sink, source) {
                    let Some(hostile) = self.inject(&context, source, &value) else {
                        continue;
                    };
                    if let Ok(rendered) = render_template(self.source, &hostile)
                        && !is_json(&rendered)
                    {
                        return Some((source.clone(), value, rendered));
                    }
                }
            }
        }
        None
    }

    fn request(&self, source: &Source, value: &str) -> ConcreteRequest {
        let method = self
            .mock
            .request
            .methods
            .first()
            .map_or("GET", Method::as_str);
        let sent = match source {
            Source::Capture(name) => self.sent_as(name, value).map(|sent| (name.as_str(), sent)),
            _ => None,
        };
        let path = self.path(sent.as_ref().map(|(name, sent)| (*name, sent.as_str())));
        let mut request = ConcreteRequest::new(method, path);
        match source {
            Source::Query(name) => {
                request.url = format!("{}?{name}={}", request.url, urlencoding::encode(value));
            }
            Source::Header(name) => request.headers.push((name.clone(), value.to_string())),
            Source::BodyField(path) => {
                let body = path
                    .iter()
                    .rev()
                    .fold(JsonValue::from(value), |inner, key| {
                        JsonValue::Object(JsonMap::from_iter([(key.clone(), inner)]))
                    });
                request.body = Some(body.to_string());
            }
            Source::Body => request.body = Some(value.to_string()),
            _ => {}
        }
        request
    }

    /// A path of the mock, with one capture set to a chosen value.
    fn path(&self, chosen: Option<(&str, &str)>) -> String {
        let pattern = self.mock.request.url_patterns.first();
        if let (Some(UrlPattern::Regex(regex)), Some((name, value))) = (pattern, chosen) {
            let text = regex.as_str();
            let text = text.strip_prefix('^').unwrap_or(text);
            let text = text.strip_suffix('$').unwrap_or(text);
            if let Some(inner) = self.captures.get(name) {
                for open in [format!("(?P<{name}>"), format!("(?<{name}>")] {
                    let group = format!("{open}{inner})");
                    let pinned = text.replacen(&group, &regex::escape(value), 1);
                    if pinned != text
                        && let Some(path) = Sfa::from_anchored_regex(&pinned, self.max_states)
                            .ok()
                            .and_then(|l| l.shortest_witness())
                    {
                        return path;
                    }
                }
            }
        }
        pattern
            .and_then(|p| Sfa::from_url_path_pattern(p, self.max_states).ok())
            .and_then(|l| l.shortest_witness())
            .unwrap_or_else(|| "/".to_string())
    }
}

/// Check that request data interpolated into a JSON template cannot break the
/// JSON it is written into (`V012`, or `U009` when that is undecided).
pub(super) fn check_injection(
    mock: &MockDefinition,
    source: &str,
    max_states: usize,
    output: &mut ContractProofOutput,
) {
    let undecided = |detail: String| {
        let mut finding = unchecked(
            "U009",
            "unchecked-template",
            mock.id.to_string(),
            format!(
                "whether request data can break the JSON of mock `{}` is undecided: {detail}",
                mock.id
            ),
        );
        finding.location.clone_from(&mock.source_file);
        finding
    };
    let Some(nodes) = parse(source) else {
        output
            .findings
            .push(undecided("the template could not be parsed".to_string()));
        return;
    };
    if !is_json_template(mock, &nodes) {
        return;
    }
    let captures = capture_patterns(mock);
    let mut interpreter = Interpreter {
        captures: &captures,
        query: matched_query(mock, max_states),
        paths: request_paths(mock, max_states),
        max_states,
        out: Analysis::default(),
    };
    interpreter.run(&nodes, States::from([Lexer::Outside]), &mut Env::new());
    let Analysis {
        safe,
        suspects,
        unknown,
    } = interpreter.out;

    let followed = unknown.is_empty();
    if !followed {
        let tags: Vec<String> = unknown.into_iter().map(|t| format!("`{t}`")).collect();
        output.findings.push(undecided(format!(
            "the data flow through {} is not followed",
            tags.join(", ")
        )));
    }
    if suspects.is_empty() {
        if followed && !safe.is_empty() {
            output.proofs.extend(
                Proof::by_derivation(
                    CheckCategory::Contract,
                    mock.id.to_string(),
                    "request data cannot break the JSON syntax of the rendered template",
                    safe.iter()
                        .map(|expr| {
                            format!("`{{{{ {expr} }}}}` is encoded, numeric, or a capture whose pattern excludes breaking characters")
                        })
                        .collect(),
                )
                .map(|p| p.assuming("values that do not come from the request render valid JSON")),
            );
        }
        return;
    }

    let replay = Replay {
        mock,
        source,
        captures: &captures,
        max_states,
    };
    let mut reported = BTreeSet::new();
    for sink in &suspects {
        let Some((origin, value, rendered)) = replay.break_output(sink) else {
            output.findings.push(undecided(format!(
                "`{{{{ {} }}}}` carries request data that is not visibly encoded, and no tried value broke the output",
                sink.expr
            )));
            continue;
        };
        if !reported.insert(origin.clone()) {
            continue;
        }
        let place = if sink.state == Lexer::Outside {
            "as an unquoted value"
        } else {
            "inside a quoted string"
        };
        let mut finding = violated(
            "V012",
            "template-json-injection",
            DiagnosticSeverity::Error,
            format!("{} ({origin})", mock.id),
            format!(
                "mock `{}` interpolates `{{{{ {} }}}}` {place} of a JSON body, and `{origin}` = {value:?} makes it malformed JSON",
                mock.id, sink.expr
            ),
        );
        finding.location.clone_from(&mock.source_file);
        finding.fix_hint = Some(format!(
            "Drop the surrounding quotes and encode the whole value: `{{{{ {origin} | json_encode }}}}`, or `{{{{ (\"prefix \" ~ {origin}) | json_encode }}}}` when it is part of a longer string."
        ));
        finding.counterexample = Some(Counterexample::single(
            format!(
                "`{origin}` = {value:?} renders malformed JSON: `{}`",
                rendered.trim()
            ),
            replay.request(&origin, &value),
            Some("valid JSON response body".to_string()),
            Some(format!(
                "invalid JSON rendered from `{{{{ {} }}}}`",
                sink.expr
            )),
            true,
        ));
        output.findings.push(finding);
    }
}
