//! String constraints as pairs of regular languages.
//!
//! A constraint whose exact language is not known (a `pattern` two regex
//! dialects disagree on, a loosely specified `format`) is held between an inner
//! language, whose members certainly satisfy it, and an outer language, whose
//! non-members certainly do not.

use std::cell::RefCell;
use std::net::Ipv6Addr;

use rustc_hash::FxHashMap;
use serde_json::Value as JsonValue;

use super::decimal::Decimal;
use super::expr::{SchemaExpr, TypeMask};
use crate::sfa::{RegAst, Sfa};

/// Longest counted repetition put into an automaton.
const MAX_COUNTED_LENGTH: usize = 1000;

#[derive(Debug, Clone)]
pub(super) struct StringBounds {
    pub inner: RegAst,
    pub outer: RegAst,
}

impl StringBounds {
    fn exact(language: RegAst) -> Self {
        Self {
            inner: language.clone(),
            outer: language,
        }
    }

    pub(super) fn all() -> Self {
        Self::exact(RegAst::any_utf8_star())
    }

    pub(super) fn none() -> Self {
        Self::exact(RegAst::Empty)
    }

    pub(super) fn unknown() -> Self {
        Self {
            inner: RegAst::Empty,
            outer: RegAst::any_utf8_star(),
        }
    }

    fn and(self, other: Self) -> Self {
        let meet = |a, b| RegAst::Inter(Box::new(a), Box::new(b));
        Self {
            inner: meet(self.inner, other.inner),
            outer: meet(self.outer, other.outer),
        }
    }

    pub(super) fn or(self, other: Self) -> Self {
        Self {
            inner: RegAst::Alt(vec![self.inner, other.inner]),
            outer: RegAst::Alt(vec![self.outer, other.outer]),
        }
    }

    fn negated(self) -> Self {
        Self {
            inner: RegAst::Compl(Box::new(self.outer)),
            outer: RegAst::Compl(Box::new(self.inner)),
        }
    }

    /// The inner language, or the empty one when it cannot be built.
    pub(super) fn inner_sfa(&self, max_states: usize) -> Sfa {
        Sfa::compile(&self.inner, max_states).unwrap_or_else(|_| Sfa::empty())
    }

    /// The outer language, or every string when it cannot be built.
    pub(super) fn outer_sfa(&self, max_states: usize) -> Sfa {
        Sfa::compile(&self.outer, max_states).unwrap_or_else(|_| Sfa::all_utf8())
    }
}

/// The strings satisfying `expr`, bounded from both sides.
pub(super) fn bounds(expr: &SchemaExpr) -> StringBounds {
    match expr {
        SchemaExpr::Top
        | SchemaExpr::Number { .. }
        | SchemaExpr::Object { .. }
        | SchemaExpr::Array { .. } => StringBounds::all(),
        SchemaExpr::Bottom => StringBounds::none(),
        SchemaExpr::Const(value) => literals(std::slice::from_ref(value)),
        SchemaExpr::Enum(values) => literals(values),
        SchemaExpr::Types(mask) => {
            if mask.contains(TypeMask::STRING) {
                StringBounds::all()
            } else {
                StringBounds::none()
            }
        }
        SchemaExpr::String {
            min_len,
            max_len,
            pattern,
        } => {
            let mut out = length_bounds(min_len.unwrap_or(0), *max_len);
            if let Some(pattern) = pattern {
                out = out.and(pattern_bounds(pattern));
            }
            out
        }
        SchemaExpr::Format(name) => format_bounds(name),
        SchemaExpr::Opaque { applies, .. } => {
            if applies.contains(TypeMask::STRING) {
                StringBounds::unknown()
            } else {
                StringBounds::all()
            }
        }
        SchemaExpr::AllOf(items) => items
            .iter()
            .fold(StringBounds::all(), |acc, item| acc.and(bounds(item))),
        SchemaExpr::AnyOf(items) => items
            .iter()
            .fold(StringBounds::none(), |acc, item| acc.or(bounds(item))),
        SchemaExpr::OneOf(items) => {
            let items: Vec<StringBounds> = items.iter().map(bounds).collect();
            one_of(&items)
        }
        SchemaExpr::Not(inner) => bounds(inner).negated(),
    }
}

fn literals(values: &[JsonValue]) -> StringBounds {
    StringBounds::exact(RegAst::Alt(
        values
            .iter()
            .filter_map(JsonValue::as_str)
            .map(RegAst::literal)
            .collect(),
    ))
}

fn length_bounds(min: usize, max: Option<usize>) -> StringBounds {
    if min == 0 && max.is_none() {
        return StringBounds::all();
    }
    let chars = |min: usize, max: Option<usize>| RegAst::Repeat {
        inner: Box::new(RegAst::any_utf8_char()),
        min: u32::try_from(min).unwrap_or(u32::MAX),
        max: max.map(|m| u32::try_from(m).unwrap_or(u32::MAX)),
    };
    if min <= MAX_COUNTED_LENGTH && max.is_none_or(|m| m <= MAX_COUNTED_LENGTH) {
        if max.is_some_and(|m| m < min) {
            return StringBounds::none();
        }
        return StringBounds::exact(chars(min, max));
    }
    StringBounds {
        inner: if min <= MAX_COUNTED_LENGTH {
            chars(min, Some(MAX_COUNTED_LENGTH))
        } else {
            RegAst::Empty
        },
        outer: chars(min.min(MAX_COUNTED_LENGTH), None),
    }
}

/// `x` matches exactly one branch iff some branch holds it and no other does.
fn one_of(items: &[StringBounds]) -> StringBounds {
    let mut out = StringBounds::none();
    for (i, item) in items.iter().enumerate() {
        let alone = items
            .iter()
            .enumerate()
            .filter(|(j, _)| *j != i)
            .fold(item.clone(), |acc, (_, other)| {
                acc.and(other.clone().negated())
            });
        out = out.or(alone);
    }
    out
}

/// Rewrite a pattern so the Rust engine reads it the way ECMA-262 does.
///
/// `None` when the pattern uses class syntax whose reading would still differ.
fn ecma_reading(pattern: &str) -> Option<String> {
    const SPACE: &str = "\\t\\n\\x0B\\x0C\\r \\x{a0}\\x{1680}\\x{2000}-\\x{200a}\\x{2028}\\x{2029}\\x{202f}\\x{205f}\\x{3000}\\x{feff}";
    let inline_flags = pattern
        .split("(?")
        .skip(1)
        .any(|rest| rest.starts_with(|c: char| c.is_ascii_alphabetic() || c == '-'));
    if inline_flags && !pattern.contains("(?P<") {
        return Some(pattern.to_string());
    }
    let mut out = String::with_capacity(pattern.len());
    let mut chars = pattern.chars().peekable();
    let mut in_class = false;
    while let Some(ch) = chars.next() {
        match ch {
            '\\' => {
                let escaped = chars.next()?;
                match escaped {
                    'd' => out.push_str("[0-9]"),
                    'D' => out.push_str("[^0-9]"),
                    'w' => out.push_str("[0-9A-Za-z_]"),
                    'W' => out.push_str("[^0-9A-Za-z_]"),
                    's' => {
                        out.push('[');
                        out.push_str(SPACE);
                        out.push(']');
                    }
                    'S' => {
                        out.push_str("[^");
                        out.push_str(SPACE);
                        out.push(']');
                    }
                    'b' if in_class => out.push_str("\\x08"),
                    'b' => out.push_str("(?-u:\\b)"),
                    other => {
                        out.push('\\');
                        out.push(other);
                    }
                }
            }
            '[' if in_class => out.push_str("\\["),
            '[' => {
                in_class = true;
                out.push('[');
                if chars.peek() == Some(&'^') {
                    chars.next();
                    out.push('^');
                }
                // `[]` and `[^]` are complete classes there, literals here.
                if chars.peek() == Some(&']') {
                    return None;
                }
            }
            ']' if in_class => {
                in_class = false;
                out.push(']');
            }
            '&' | '~' if in_class => {
                out.push('\\');
                out.push(ch);
            }
            '-' if in_class && chars.peek() == Some(&'-') => return None,
            '.' if !in_class => out.push_str("[^\\n\\r\\x{2028}\\x{2029}]"),
            other => out.push(other),
        }
    }
    Some(out)
}

fn pattern_bounds(pattern: &str) -> StringBounds {
    let Some(ecma) = ecma_reading(pattern) else {
        return StringBounds::unknown();
    };
    let Ok(native) = RegAst::from_regex(pattern) else {
        return StringBounds::unknown();
    };
    if ecma == pattern {
        return StringBounds::exact(native);
    }
    RegAst::from_regex(&ecma).map_or_else(
        |_| StringBounds::unknown(),
        |ecma| StringBounds {
            inner: RegAst::Inter(Box::new(native.clone()), Box::new(ecma.clone())),
            outer: RegAst::Alt(vec![native, ecma]),
        },
    )
}

thread_local! {
    static REGEXES: RefCell<FxHashMap<String, Option<regex::Regex>>> =
        RefCell::new(FxHashMap::default());
}

fn regex_matches(pattern: &str, text: &str) -> Option<bool> {
    REGEXES.with(|cache| {
        let mut cache = cache.borrow_mut();
        if !cache.contains_key(pattern) {
            cache.insert(pattern.to_string(), regex::Regex::new(pattern).ok());
        }
        cache
            .get(pattern)?
            .as_ref()
            .map(|regex| regex.is_match(text))
    })
}

/// `None` when the pattern does not compile here, or when the ECMA-262 reading
/// JSON Schema prescribes and the reading the runtime uses disagree on `text`.
pub(super) fn pattern_matches(pattern: &str, text: &str) -> Option<bool> {
    let native = regex_matches(pattern, text)?;
    let ecma = regex_matches(&ecma_reading(pattern)?, text)?;
    (native == ecma).then_some(native)
}

const DATE: &str = "(?:[0-9]{4}-(?:(?:0[13578]|1[02])-(?:0[1-9]|[12][0-9]|3[01])|(?:0[469]|11)-(?:0[1-9]|[12][0-9]|30)|02-(?:0[1-9]|1[0-9]|2[0-8]))|(?:[0-9]{2}(?:0[48]|[2468][048]|[13579][26])|(?:[02468][048]|[13579][26])00)-02-29)";
const HOUR_MINUTE: &str = "(?:[01][0-9]|2[0-3]):[0-5][0-9]";
const IPV4: &str = r"^(?:(?:25[0-5]|2[0-4][0-9]|1[0-9]{2}|[1-9]?[0-9])\.){3}(?:25[0-5]|2[0-4][0-9]|1[0-9]{2}|[1-9]?[0-9])$";

enum FormatLanguage {
    /// Not an assertion about this kind of value.
    Annotation,
    Exact(String),
    Between(String, String),
    Unknown,
}

fn format_language(name: &str) -> FormatLanguage {
    use FormatLanguage::{Annotation, Between, Exact, Unknown};
    let between = |inner: &str, outer: &str| Between(inner.to_string(), outer.to_string());
    match name {
        "password" | "binary" => Annotation,
        "uuid" => {
            Exact("^[0-9a-fA-F]{8}-(?:[0-9a-fA-F]{4}-){3}[0-9a-fA-F]{12}$".to_string())
        }
        "date" => Exact(format!("^{DATE}$")),
        "ipv4" => Exact(IPV4.to_string()),
        "date-time" => Between(
            format!(
                r"^{DATE}T{HOUR_MINUTE}:[0-5][0-9](?:\.[0-9]{{1,9}})?(?:Z|[+-]{HOUR_MINUTE})$"
            ),
            r"^[0-9]{4}-[0-9]{2}-[0-9]{2}[Tt ][0-9]{2}:[0-9]{2}:[0-9]{2}(?:\.[0-9]+)?(?:[Zz]|[+-][0-9]{2}:[0-9]{2})$".to_string(),
        ),
        "time" => Between(
            format!("^{HOUR_MINUTE}:[0-5][0-9]Z$"),
            r"^[0-9]{2}:[0-9]{2}:[0-9]{2}(?:\.[0-9]+)?(?:[Zz]|[+-][0-9]{2}:[0-9]{2})$".to_string(),
        ),
        "email" => between(
            r"^[a-zA-Z0-9_-]{1,32}(?:\.[a-zA-Z0-9_]{1,15}){0,1}@[a-zA-Z0-9]{1,20}(?:\.[a-zA-Z0-9]{1,20}){1,3}$",
            r"^(?s:.)+@(?s:.)+$",
        ),
        "idn-email" => between(
            r"^[a-zA-Z0-9]{1,20}@[a-zA-Z0-9]{1,20}\.[a-zA-Z]{2,10}$",
            r"^(?s:.)+@(?s:.)+$",
        ),
        "ipv6" => between(
            "^(?:::1|[0-9a-f]{1,4}(?::[0-9a-f]{1,4}){7})$",
            r"^[0-9a-fA-F:.]{2,45}$",
        ),
        "hostname" => between(
            r"^[a-z0-9]{1,20}(?:\.[a-z][a-z0-9]{0,19}){0,3}$",
            r"^[A-Za-z0-9._-]+$",
        ),
        "uri" => between(
            r"^https?://[a-z0-9]{1,20}(?:\.[a-z][a-z0-9]{1,19}){1,3}(?:/[a-zA-Z0-9._-]*)*$",
            r"^[A-Za-z][A-Za-z0-9+.-]*:",
        ),
        "url" | "iri" => between(
            r"^https?://[a-z0-9]{1,20}(?:\.[a-z][a-z0-9]{1,19}){1,3}(?:/[a-zA-Z0-9._-]*)*$",
            "",
        ),
        "byte" => between("^(?:[A-Za-z0-9+/]{4})*$", ""),
        _ => Unknown,
    }
}

fn format_bounds(name: &str) -> StringBounds {
    match format_language(name) {
        FormatLanguage::Annotation => StringBounds::all(),
        FormatLanguage::Unknown => StringBounds::unknown(),
        FormatLanguage::Exact(pattern) => RegAst::from_regex(&pattern)
            .map_or_else(|_| StringBounds::unknown(), StringBounds::exact),
        FormatLanguage::Between(inner, outer) => StringBounds {
            inner: RegAst::from_regex(&inner).unwrap_or(RegAst::Empty),
            outer: RegAst::from_regex(&outer).unwrap_or_else(|_| RegAst::any_utf8_star()),
        },
    }
}

/// Integer range a numeric `format` names, when it names one.
pub(super) fn format_integer_range(name: &str) -> Option<(Decimal, Decimal)> {
    match name {
        "int32" => Some((
            Decimal::int(i64::from(i32::MIN)),
            Decimal::int(i64::from(i32::MAX)),
        )),
        "int64" => Some((Decimal::int(i64::MIN), Decimal::int(i64::MAX))),
        _ => None,
    }
}

/// A `format` nobody defines, which JSON Schema treats as an annotation.
pub(super) fn is_custom_format(name: &str) -> bool {
    matches!(format_language(name), FormatLanguage::Unknown) && !is_numeric_format(name)
}

pub(super) fn is_numeric_format(name: &str) -> bool {
    matches!(name, "int32" | "int64" | "float" | "double")
}

pub(super) fn format_matches(name: &str, value: &JsonValue) -> Option<bool> {
    match value {
        JsonValue::Number(number) => {
            if let Some((min, max)) = format_integer_range(name) {
                let number = Decimal::from_number(number)?;
                // Whether `int32` rejects anything is left open by OpenAPI.
                return (number.is_integer() && number >= min && number <= max).then_some(true);
            }
            (!is_custom_format(name)).then_some(true)
        }
        JsonValue::String(text) => {
            if name == "ipv6" {
                return Some(text.parse::<Ipv6Addr>().is_ok());
            }
            match format_language(name) {
                FormatLanguage::Annotation => Some(true),
                FormatLanguage::Unknown => None,
                FormatLanguage::Exact(pattern) => regex_matches(&pattern, text),
                FormatLanguage::Between(inner, outer) => {
                    if regex_matches(&inner, text)? {
                        Some(true)
                    } else if regex_matches(&outer, text)? {
                        None
                    } else {
                        Some(false)
                    }
                }
            }
        }
        _ => Some(true),
    }
}

/// A conventional member of `format`, preferred over the shortest one.
pub(super) fn format_sample(name: &str) -> Option<&'static str> {
    Some(match name {
        "uuid" => "00000000-0000-4000-8000-000000000000",
        "email" | "idn-email" => "user@example.com",
        "date-time" => "2026-01-01T00:00:00Z",
        "date" => "2026-01-01",
        "time" => "00:00:00Z",
        "uri" | "url" | "iri" => "https://example.com",
        "ipv4" => "127.0.0.1",
        "ipv6" => "::1",
        "hostname" => "example.com",
        "byte" => "AAAA",
        _ => return None,
    })
}
