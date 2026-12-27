//! What a Tera expression evaluates to, without running it.
//!
//! Follows Tera 2: a filter binds to the operand before it, arithmetic is only
//! defined on numbers, `~` joins text, and `and`/`or` hand back an operand.
//! `tests::types_hold_when_rendered` compares every claim with the engine.

use std::collections::{BTreeMap, BTreeSet};

/// Request data an expression reads.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Source {
    Capture(String),
    Query(String),
    Header(String),
    BodyField(Vec<String>),
    Body,
    Path,
    Uri,
    /// A whole map, or an index that is not a literal.
    Dynamic(&'static str),
}

impl std::fmt::Display for Source {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Capture(name) => write!(f, "captures.{name}"),
            Self::Query(name) => write!(f, "query.{name}"),
            Self::Header(name) => write!(f, "headers.{name}"),
            Self::BodyField(path) => write!(f, "body_json.{}", path.join(".")),
            Self::Body => f.write_str("body"),
            Self::Path => f.write_str("path"),
            Self::Uri => f.write_str("uri"),
            Self::Dynamic(root) => f.write_str(root),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Kind {
    Int,
    /// A finite number, as long as arithmetic does not overflow.
    Finite,
    /// A number that can be `NaN` or infinite, which JSON has no spelling for.
    Number,
    Bool,
    /// One complete JSON value.
    Json,
    Text,
    List,
    Unknown,
}

impl Kind {
    const fn is_number(self) -> bool {
        matches!(self, Self::Int | Self::Finite | Self::Number)
    }

    /// Whether it prints as one JSON scalar or document.
    pub(super) const fn is_json(self) -> bool {
        matches!(self, Self::Int | Self::Finite | Self::Bool | Self::Json)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Value {
    /// Request data the value depends on.
    pub(super) sources: BTreeSet<Source>,
    pub(super) kind: Kind,
    /// Request data whose characters can show up in the printed value, next to
    /// characters that are harmless inside a JSON string. `None` when anything can.
    pub(super) shows: Option<BTreeSet<Source>>,
    /// Whether the value is one source, unchanged.
    pub(super) verbatim: bool,
    /// Whether it can be `NaN` or infinite, or hold such a number. Only
    /// `float` on text and overflow make one; JSON data never does.
    nan: bool,
}

impl Value {
    fn constant(kind: Kind) -> Self {
        Self {
            sources: BTreeSet::new(),
            kind,
            shows: Some(BTreeSet::new()),
            verbatim: false,
            nan: false,
        }
    }

    /// JSON data nothing is known about.
    fn data(sources: BTreeSet<Source>) -> Self {
        Self {
            nan: false,
            ..Self::unknown(sources)
        }
    }

    pub(super) fn unknown(sources: BTreeSet<Source>) -> Self {
        Self {
            sources,
            kind: Kind::Unknown,
            shows: None,
            verbatim: false,
            nan: true,
        }
    }

    fn of(source: Source) -> Self {
        let sources = BTreeSet::from([source]);
        Self {
            shows: Some(sources.clone()),
            sources,
            kind: Kind::Text,
            verbatim: true,
            nan: false,
        }
    }

    fn with_kind(self, kind: Kind) -> Self {
        Self {
            kind,
            verbatim: false,
            nan: match kind {
                Kind::Number => true,
                Kind::Unknown => self.nan,
                _ => false,
            },
            shows: match kind {
                Kind::Int | Kind::Finite | Kind::Number | Kind::Bool => Some(BTreeSet::new()),
                Kind::Json | Kind::Unknown => None,
                Kind::Text | Kind::List => self.shows,
            },
            ..self
        }
    }

    fn reading(mut self, other: &Self) -> Self {
        self.sources.extend(other.sources.iter().cloned());
        self
    }

    /// Either of the two.
    pub(super) fn join(self, other: &Self) -> Self {
        if self == *other {
            return self;
        }
        let kind = match (self.kind, other.kind) {
            (a, b) if a == b => a,
            (Kind::Number, b) if b.is_number() => Kind::Number,
            (a, Kind::Number) if a.is_number() => Kind::Number,
            (a, b) if a.is_number() && b.is_number() => Kind::Finite,
            (a, b) if a.is_json() && b.is_json() => Kind::Json,
            (Kind::Json | Kind::List | Kind::Unknown, _)
            | (_, Kind::Json | Kind::List | Kind::Unknown) => Kind::Unknown,
            _ => Kind::Text,
        };
        let shows = match (&self.shows, &other.shows) {
            (Some(a), Some(b)) if kind != Kind::Unknown => Some(a.union(b).cloned().collect()),
            _ => None,
        };
        Self {
            kind,
            shows,
            verbatim: false,
            nan: self.nan || other.nan,
            ..self.reading(other)
        }
    }

    /// One element of the value.
    pub(super) fn element(&self) -> Self {
        match self.kind {
            Kind::List => Self {
                kind: Kind::Text,
                verbatim: false,
                ..self.clone()
            },
            _ => Self {
                nan: self.nan,
                ..Self::unknown(self.sources.clone())
            },
        }
    }
}

pub(super) type Env = BTreeMap<String, Value>;

#[derive(Debug, Clone, PartialEq)]
enum Token {
    Ident(String),
    Text(String),
    Int,
    Float,
    Symbol(&'static str),
}

const SYMBOLS: [&str; 28] = [
    "**", "//", "==", "!=", "<=", ">=", "?.", "+", "-", "*", "/", "%", "~", "|", "(", ")", "[",
    "]", "{", "}", ",", ":", "=", "<", ">", ".", "?", "!",
];

fn tokenize(expr: &str) -> Option<Vec<Token>> {
    let mut out = Vec::new();
    let mut rest = expr.trim_start();
    while let Some(first) = rest.chars().next() {
        let taken = if matches!(first, '"' | '\'' | '`') {
            let inner = rest.get(1..)?;
            let end = inner.find(first)?;
            // Escapes change what the literal holds; none of them is followed.
            let text = inner.get(..end)?;
            if text.contains('\\') {
                return None;
            }
            out.push(Token::Text(text.to_string()));
            end + 2
        } else if first.is_ascii_digit() {
            let end = rest
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '.'))
                .unwrap_or(rest.len());
            let text = rest.get(..end)?;
            if text.bytes().all(|b| b.is_ascii_digit()) {
                out.push(Token::Int);
            } else {
                text.parse::<f64>().ok().filter(|f| f.is_finite())?;
                out.push(Token::Float);
            }
            end
        } else if first.is_alphabetic() || first == '_' {
            let end = rest
                .find(|c: char| !(c.is_alphanumeric() || c == '_'))
                .unwrap_or(rest.len());
            out.push(Token::Ident(rest.get(..end)?.to_string()));
            end
        } else {
            let symbol = SYMBOLS.into_iter().find(|s| rest.starts_with(s))?;
            out.push(Token::Symbol(symbol));
            symbol.len()
        };
        rest = rest.get(taken..)?.trim_start();
    }
    Some(out)
}

/// Evaluate `expr`. Syntax that is not modelled gives an unknown value that
/// still names the request data in it.
pub(super) fn evaluate(expr: &str, env: &Env) -> Value {
    let parsed = tokenize(expr).and_then(|tokens| {
        let mut parser = Parser {
            tokens: &tokens,
            at: 0,
            env,
        };
        let value = parser.ternary()?;
        (parser.at == tokens.len()).then_some(value)
    });
    parsed.unwrap_or_else(|| Value::unknown(mentioned(expr, env)))
}

/// Every source whose root name occurs in `expr`.
fn mentioned(expr: &str, env: &Env) -> BTreeSet<Source> {
    let mut out = BTreeSet::new();
    for word in expr.split(|c: char| !(c.is_alphanumeric() || c == '_')) {
        if let Some(value) = env.get(word) {
            out.extend(value.sources.iter().cloned());
        } else {
            out.extend(source_of(word, None));
        }
    }
    out
}

/// The source `root` names, narrowed to `path` when every member is known.
fn source_of(root: &str, path: Option<Vec<String>>) -> Option<Source> {
    let member = path.as_ref().and_then(|p| p.first().cloned());
    Some(match root {
        "captures" => member.map_or(Source::Dynamic("captures"), Source::Capture),
        "query" => member.map_or(Source::Dynamic("query"), Source::Query),
        "headers" => member.map_or(Source::Dynamic("headers"), Source::Header),
        "body_json" => path
            .filter(|p| !p.is_empty())
            .map_or(Source::Dynamic("body_json"), Source::BodyField),
        "body" => Source::Body,
        "path" => Source::Path,
        "uri" => Source::Uri,
        _ => return None,
    })
}

fn harmless(text: &str) -> bool {
    !text
        .chars()
        .any(|c| c == '"' || c == '\\' || c.is_control())
}

struct Parser<'a> {
    tokens: &'a [Token],
    at: usize,
    env: &'a Env,
}

impl Parser<'_> {
    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.at)
    }

    fn symbol(&mut self, wanted: &str) -> bool {
        let hit = matches!(self.peek(), Some(Token::Symbol(s)) if *s == wanted);
        self.at += usize::from(hit);
        hit
    }

    fn word(&mut self, wanted: &str) -> bool {
        let hit = matches!(self.peek(), Some(Token::Ident(s)) if s == wanted);
        self.at += usize::from(hit);
        hit
    }

    fn ident(&mut self) -> Option<String> {
        let Some(Token::Ident(name)) = self.peek() else {
            return None;
        };
        let name = name.clone();
        self.at += 1;
        Some(name)
    }

    fn ternary(&mut self) -> Option<Value> {
        let value = self.or()?;
        if !self.word("if") {
            return Some(value);
        }
        let condition = self.or()?;
        if !self.word("else") {
            return None;
        }
        let otherwise = self.ternary()?;
        Some(value.join(&otherwise).reading(&condition))
    }

    fn or(&mut self) -> Option<Value> {
        let mut left = self.and()?;
        while self.word("or") {
            left = left.join(&self.and()?);
        }
        Some(left)
    }

    fn and(&mut self) -> Option<Value> {
        let mut left = self.not()?;
        while self.word("and") {
            left = left.join(&self.not()?).join(&Value::constant(Kind::Bool));
        }
        Some(left)
    }

    fn not(&mut self) -> Option<Value> {
        if self.word("not") {
            return Some(self.not()?.with_kind(Kind::Bool));
        }
        self.comparison()
    }

    fn comparison(&mut self) -> Option<Value> {
        let mut left = self.concat()?;
        loop {
            if self.word("is") {
                self.word("not");
                self.ident()?;
                if self.symbol("(") {
                    for (_, argument) in self.arguments()? {
                        left = left.reading(&argument);
                    }
                }
                left = left.with_kind(Kind::Bool);
                continue;
            }
            let start = self.at;
            let negated = self.word("not");
            let compares = self.word("in")
                || (!negated
                    && ["==", "!=", "<=", ">=", "<", ">"]
                        .into_iter()
                        .any(|op| self.symbol(op)));
            if !compares {
                self.at = start;
                return Some(left);
            }
            let right = self.concat()?;
            left = left.reading(&right).with_kind(Kind::Bool);
        }
    }

    fn concat(&mut self) -> Option<Value> {
        let mut left = self.sum()?;
        while self.symbol("~") {
            let right = self.sum()?;
            let shows = match (&left, &right) {
                (
                    Value {
                        shows: Some(a),
                        kind: ka,
                        ..
                    },
                    Value {
                        shows: Some(b),
                        kind: kb,
                        ..
                    },
                ) if *ka != Kind::List && *kb != Kind::List => Some(a.union(b).cloned().collect()),
                _ => None,
            };
            left = Value {
                kind: Kind::Text,
                shows,
                verbatim: false,
                nan: false,
                ..left.reading(&right)
            };
        }
        Some(left)
    }

    fn sum(&mut self) -> Option<Value> {
        let mut left = self.product()?;
        while self.symbol("+") || self.symbol("-") {
            left = arithmetic(left, &self.product()?, false);
        }
        Some(left)
    }

    fn product(&mut self) -> Option<Value> {
        let mut left = self.unary()?;
        loop {
            let divides = self.symbol("/");
            if !divides && !["*", "//", "%"].into_iter().any(|op| self.symbol(op)) {
                return Some(left);
            }
            left = arithmetic(left, &self.unary()?, divides);
        }
    }

    fn unary(&mut self) -> Option<Value> {
        if self.symbol("-") {
            let value = self.unary()?;
            let zero = Value::constant(Kind::Int);
            return Some(arithmetic(zero, &value, false));
        }
        let base = self.filtered()?;
        if self.symbol("**") {
            // A power of integers can be fractional or overflow.
            let exponent = self.unary()?;
            return Some(base.reading(&exponent).with_kind(Kind::Number));
        }
        Some(base)
    }

    fn filtered(&mut self) -> Option<Value> {
        let mut value = self.primary()?;
        while self.symbol("|") {
            let name = self.ident()?;
            let arguments = if self.symbol("(") {
                self.arguments()?
            } else {
                Vec::new()
            };
            value = filter(value, &name, &arguments);
        }
        Some(value)
    }

    fn arguments(&mut self) -> Option<Vec<(String, Value)>> {
        let mut out = Vec::new();
        while !self.symbol(")") {
            let name = self.ident()?;
            if !self.symbol("=") {
                return None;
            }
            out.push((name, self.ternary()?));
            if !self.symbol(",") && !matches!(self.peek(), Some(Token::Symbol(")"))) {
                return None;
            }
        }
        Some(out)
    }

    fn primary(&mut self) -> Option<Value> {
        let token = self.peek()?.clone();
        self.at += 1;
        let value = match token {
            Token::Int => Value::constant(Kind::Int),
            Token::Float => Value::constant(Kind::Finite),
            Token::Text(text) => Value {
                shows: harmless(&text).then(BTreeSet::new),
                ..Value::constant(Kind::Text)
            },
            Token::Symbol("(") => {
                let value = self.ternary()?;
                if !self.symbol(")") {
                    return None;
                }
                value
            }
            Token::Symbol("[") => {
                let mut sources = BTreeSet::new();
                while !self.symbol("]") {
                    sources.extend(self.ternary()?.sources);
                    if !self.symbol(",") && !matches!(self.peek(), Some(Token::Symbol("]"))) {
                        return None;
                    }
                }
                Value::unknown(sources)
            }
            Token::Symbol(_) => return None,
            Token::Ident(name) => return self.named(&name),
        };
        self.members(value)
    }

    fn named(&mut self, name: &str) -> Option<Value> {
        if matches!(name, "true" | "false") {
            return Some(Value::constant(Kind::Bool));
        }
        if self.symbol("(") {
            let mut sources = BTreeSet::new();
            for (_, argument) in self.arguments()? {
                sources.extend(argument.sources);
            }
            // These answer with names the machine declares, never with the key.
            if name.starts_with("machine_") {
                return self.members(Value::data(BTreeSet::new()));
            }
            let kind = match name {
                "store_has" => Kind::Bool,
                "store_incr" => Kind::Int,
                // Nothing the engine keeps or generates holds a `NaN`.
                _ => return self.members(Value::data(sources)),
            };
            return Some(Value {
                sources,
                ..Value::constant(kind)
            });
        }
        if let Some(value) = self.env.get(name) {
            return self.members(value.clone());
        }
        let mut path = Vec::new();
        let known = loop {
            if self.symbol(".") {
                path.push(self.ident()?);
            } else if self.symbol("[") {
                match (self.tokens.get(self.at), self.tokens.get(self.at + 1)) {
                    (Some(Token::Text(key)), Some(Token::Symbol("]"))) => {
                        path.push(key.clone());
                        self.at += 2;
                    }
                    _ => break false,
                }
            } else {
                break true;
            }
        };
        if known {
            return Some(match source_of(name, Some(path)) {
                Some(source) => Value::of(source),
                None => Value::data(BTreeSet::new()),
            });
        }
        let mut value = Value::data(source_of(name, None).into_iter().collect());
        value = value.reading(&self.ternary()?);
        if !self.symbol("]") {
            return None;
        }
        self.members(value)
    }

    /// Members and indexes of something that is not request data itself.
    fn members(&mut self, mut value: Value) -> Option<Value> {
        loop {
            if self.symbol(".") {
                match self.peek() {
                    Some(Token::Ident(_) | Token::Int) => self.at += 1,
                    _ => return None,
                }
                value = Value {
                    nan: value.nan,
                    ..Value::unknown(value.sources)
                };
            } else if self.symbol("[") {
                let index = self.ternary()?;
                if !self.symbol("]") {
                    return None;
                }
                value = value.element().reading(&index);
            } else {
                return Some(value);
            }
        }
    }
}

fn arithmetic(left: Value, right: &Value, divides: bool) -> Value {
    let kind = match (left.kind, right.kind) {
        _ if left.nan || right.nan => Kind::Number,
        (Kind::Int, Kind::Int) if !divides => Kind::Int,
        // Text makes the engine fail, and JSON numbers are finite.
        _ => Kind::Finite,
    };
    left.reading(right).with_kind(kind)
}

fn filter(value: Value, name: &str, arguments: &[(String, Value)]) -> Value {
    let mut value = value;
    for (_, argument) in arguments {
        value = value.reading(argument);
    }
    let argument = |wanted: &str| arguments.iter().find(|(n, _)| n == wanted).map(|(_, v)| v);
    // Characters the arguments can add to the result.
    let added = arguments
        .iter()
        .try_fold(BTreeSet::new(), |mut all, (_, argument)| {
            all.extend(argument.shows.clone()?);
            Some(all)
        });
    let (kind, nan) = (value.kind, value.nan);
    let reshaped = |value: Value, kind: Kind| Value {
        kind,
        verbatim: false,
        shows: value
            .shows
            .as_ref()
            .zip(added.as_ref())
            .map(|(a, b)| a.union(b).cloned().collect()),
        ..value
    };
    match name {
        "safe" => value,
        "json_encode" | "json_value" => value.with_kind(Kind::Json),
        "int" | "length" | "wordcount" => value.with_kind(Kind::Int),
        "float" => value.with_kind(match kind {
            Kind::Int | Kind::Finite if !nan => Kind::Finite,
            _ => Kind::Number,
        }),
        "abs" | "round" => value.with_kind(match kind {
            Kind::Int if name == "abs" => Kind::Int,
            _ if nan => Kind::Number,
            _ => Kind::Finite,
        }),
        "default" => match argument("value") {
            Some(fallback) => value.join(fallback),
            None => Value::unknown(value.sources),
        },
        "base64_encode" | "base64_encode_urlsafe" => Value {
            shows: Some(BTreeSet::new()),
            kind: Kind::Text,
            verbatim: false,
            ..value
        },
        "trim" if kind == Kind::Text => value,
        "upper" | "lower" | "trim_start" | "trim_end" | "capitalize" | "title" | "truncate"
        | "replace" | "reverse" | "escape" | "escape_html"
            if kind == Kind::Text =>
        {
            reshaped(value, Kind::Text)
        }
        "split" if kind == Kind::Text => reshaped(value, Kind::List),
        "first" | "last" | "nth" | "join" if kind == Kind::List => reshaped(value, Kind::Text),
        _ => Value::unknown(value.sources),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use ferrimock::template::render_template;
    use ferrimock::types::RequestContext;
    use proptest::prelude::*;
    use serde_json::{Value as JsonValue, json};

    use super::*;

    fn context(text: &str, number: f64) -> RequestContext {
        let mut ctx = RequestContext::new();
        ctx.path = format!("/a/{text}/b");
        ctx.query.insert("q".to_string(), text.to_string());
        ctx.query.insert("n".to_string(), "7".to_string());
        ctx.body_json = Some(json!({ "n": 3, "f": number, "s": text, "l": [text, 1] }));
        ctx
    }

    fn arb_expr() -> impl Strategy<Value = String> {
        let leaf = prop::sample::select(vec![
            "query.q",
            "query.n",
            "body_json.n",
            "body_json.f",
            "body_json.s",
            "body_json.l",
            "path",
            "1",
            "2.5",
            "true",
            "\"x\"",
            "'\"'",
            "missing",
            "query",
        ])
        .prop_map(str::to_string);
        leaf.prop_recursive(4, 20, 3, |inner| {
            let filters = prop::sample::select(vec![
                "int",
                "float",
                "length",
                "round",
                "abs",
                "json_encode",
                "json_value",
                "upper",
                "trim",
                "truncate(length=2)",
                "split(pat='/')",
                "split(pat='/') | nth(n=1)",
                "first",
                "join(sep=',')",
                "default(value=0)",
                "default(value='\"')",
                "title",
                "reverse",
                "replace(from='x', to='\"')",
                "base64_encode",
                "escape",
            ]);
            let operators = prop::sample::select(vec![
                "+", "-", "*", "/", "//", "%", "**", "~", "==", "<", ">=", "and", "or", "in",
            ]);
            prop_oneof![
                3 => (inner.clone(), filters).prop_map(|(e, f)| format!("({e}) | {f}")),
                3 => (inner.clone(), operators, inner.clone())
                    .prop_map(|(a, o, b)| format!("{a} {o} {b}")),
                1 => inner.clone().prop_map(|e| format!("({e})")),
                1 => inner.clone().prop_map(|e| format!("not {e}")),
                1 => inner.clone().prop_map(|e| format!("-{e}")),
                1 => (inner.clone(), inner.clone(), inner.clone())
                    .prop_map(|(a, c, b)| format!("{a} if {c} else {b}")),
                1 => inner.prop_map(|e| format!("{e} is defined")),
            ]
        })
    }

    proptest! {
        #![proptest_config(ProptestConfig {
            cases: ProptestConfig::default().cases.max(2_000),
            ..ProptestConfig::default()
        })]

        #[test]
        fn types_hold_when_rendered(expr in arb_expr()) {
            let value = evaluate(&expr, &Env::new());
            for (text, number) in [
                ("x", 1.5), ("\"", -0.5), ("7", 1e3), ("nan", 2.0), ("inf", 0.0), ("a\\\n", 9.0),
            ] {
                let Ok(printed) = render_template(&format!("{{{{ {expr} }}}}"), &context(text, number))
                else {
                    continue;
                };
                if value.kind.is_json() {
                    prop_assert!(
                        serde_json::from_str::<JsonValue>(&printed).is_ok(),
                        "{expr} is {:?} but prints {printed:?}", value.kind
                    );
                }
                let hostile = [
                    Source::Query("q".to_string()),
                    Source::BodyField(vec!["s".to_string()]),
                    Source::BodyField(vec!["l".to_string()]),
                    Source::Path,
                    Source::Dynamic("query"),
                ];
                let clean = value
                    .shows
                    .as_ref()
                    .is_some_and(|shown| hostile.iter().all(|h| !shown.contains(h)));
                if value.kind != Kind::List && clean {
                    prop_assert!(
                        harmless(&printed),
                        "{expr} shows only {:?} but prints {printed:?}", value.shows
                    );
                }
            }
        }
    }

    #[test]
    fn numbers_read_from_text_can_be_nan() {
        let kind = |expr: &str| evaluate(expr, &Env::new()).kind;
        assert_eq!(kind("query.q | float"), Kind::Number);
        assert_eq!(kind("(query.q | float) * 2"), Kind::Number);
        assert_eq!(kind("((query.page | int) - 1) * 20"), Kind::Int);
        assert_eq!(
            kind("-((body_json.s | float) | default(value='x'))"),
            Kind::Number
        );
        assert_eq!(kind("[query.q | float][0] + 1"), Kind::Number);
        assert_eq!(kind("body_json.a * body_json.b"), Kind::Finite);
        assert_eq!(kind("query.q > 3 and query.p"), Kind::Text);
        let quoted = evaluate("query.n | replace(from='7', to='\"')", &Env::new());
        assert_eq!(quoted.shows, None);
    }
}
