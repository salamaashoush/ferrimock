//! Parameter values as the text a request carries.

use ferrimock::spec::infer::openapi::document::{
    Operation, OperationTable, ParamIn, Parameter, SchemaBook, Segment,
};
use ferrimock::spec::validate::ValidationDirection;
use serde_json::Value as JsonValue;

use super::decimal::Decimal;
use super::expr::{SchemaExpr, TypeMask, evaluate};
use super::strings::{self, StringBounds};
use super::subtype::{NumberFacts, assume, generate_witness, restrict};
use crate::sfa::{ByteSet, RegAst, Sfa};
use crate::verdict::UncheckedReason;

/// Largest number of excluded or listed integers spelled out in a language.
const MAX_LISTED: i64 = 256;

pub(super) fn parameter_schema(param: &Parameter, book: &SchemaBook) -> SchemaExpr {
    param.schema.as_ref().map_or(SchemaExpr::Top, |schema| {
        SchemaExpr::lower_schema_ref(schema, book, ValidationDirection::Request)
    })
}

fn regex(pattern: &str) -> RegAst {
    RegAst::from_regex(pattern).unwrap_or(RegAst::Empty)
}

fn decimal_text(value: Decimal) -> Option<String> {
    value.to_json().map(|v| v.to_string())
}

/// Integers in canonical decimal form that satisfy `known`.
fn integer_text(known: &[SchemaExpr]) -> StringBounds {
    let facts = NumberFacts::of(known, true);
    if let Some(values) = facts.values() {
        let mut out = StringBounds::none();
        for value in values {
            let (Some(text), Some(json)) = (decimal_text(value), value.to_json()) else {
                return StringBounds::unknown();
            };
            match verdict(known, &json) {
                Some(true) => out.inner = RegAst::Alt(vec![out.inner, RegAst::literal(&text)]),
                Some(false) => continue,
                None => {}
            }
            out.outer = RegAst::Alt(vec![out.outer, RegAst::literal(&text)]);
        }
        return out;
    }
    let small = |bound: Decimal| {
        (0..=MAX_LISTED)
            .find(|n| Decimal::int(*n) == bound)
            .map(|n| RegAst::Alt((0..n).map(|k| RegAst::literal(&k.to_string())).collect()))
    };
    let minimum = facts.min.map(|b| b.value);
    let outer = match minimum {
        Some(min) if min >= Decimal::ZERO => {
            let natural = regex("^(?:0|[1-9][0-9]*)$");
            match small(min) {
                Some(below) => RegAst::Diff(Box::new(natural), Box::new(below)),
                None => natural,
            }
        }
        _ => regex("^(?:0|-?[1-9][0-9]*)$"),
    };
    let only_minimum = known.iter().all(|h| {
        matches!(
            h,
            SchemaExpr::Number {
                max: None,
                multiple_of: None,
                ..
            }
        ) || matches!(h, SchemaExpr::Format(name) if strings::is_numeric_format(name))
    }) && facts.max.is_none()
        && minimum.is_none_or(|min| small(min).is_some());
    let inner = if only_minimum {
        // Short enough for every integer format.
        RegAst::Inter(Box::new(outer.clone()), Box::new(regex("^-?[0-9]{1,9}$")))
    } else {
        RegAst::Empty
    };
    StringBounds { inner, outer }
}

fn verdict(known: &[SchemaExpr], value: &JsonValue) -> Option<bool> {
    evaluate(&SchemaExpr::AllOf(known.to_vec()), value)
}

/// The texts a parameter with this schema can carry. Numbers and booleans are
/// assumed to be sent in their canonical JSON spelling.
pub(super) fn text_bounds(schema: &SchemaExpr) -> StringBounds {
    let mut out = StringBounds::none();
    for kind in TypeMask::EACH {
        let restricted = restrict(schema, kind);
        if matches!(restricted, SchemaExpr::Bottom) {
            continue;
        }
        let mut known = Vec::new();
        assume(restricted.clone(), &mut known);
        let texts = match kind {
            TypeMask::STRING => strings::bounds(&restricted),
            TypeMask::BOOL => [true, false]
                .into_iter()
                .filter(|b| verdict(&known, &JsonValue::Bool(*b)) != Some(false))
                .fold(StringBounds::none(), |acc, b| {
                    let text = RegAst::literal(if b { "true" } else { "false" });
                    let inner = if verdict(&known, &JsonValue::Bool(b)) == Some(true) {
                        text.clone()
                    } else {
                        RegAst::Empty
                    };
                    acc.or(StringBounds { inner, outer: text })
                }),
            TypeMask::INTEGER => integer_text(&known),
            TypeMask::FRACTION => StringBounds {
                inner: if known.is_empty() {
                    regex(r"^-?(?:0|[1-9][0-9]{0,8})\.[0-9]{0,8}[1-9]$")
                } else {
                    RegAst::Empty
                },
                outer: regex(r"^-?[0-9]+(?:\.[0-9]+)?(?:[eE][+-]?[0-9]+)?$"),
            },
            _ => StringBounds::unknown(),
        };
        out = out.or(texts);
    }
    out
}

fn unreserved() -> ByteSet {
    let mut set = ByteSet::range(b'a', b'z')
        .union(ByteSet::range(b'A', b'Z'))
        .union(ByteSet::range(b'0', b'9'));
    for b in *b"-._~" {
        set.insert(b);
    }
    set
}

fn many(set: ByteSet) -> RegAst {
    RegAst::Repeat {
        inner: Box::new(RegAst::CharSet(set)),
        min: 1,
        max: None,
    }
}

/// `text` as one non-empty percent-encoded path segment.
///
/// Encoding leaves unreserved characters alone; any other text turns into some
/// segment that is not purely unreserved, which is all the outer bound says.
fn segment(text: StringBounds, max_states: usize) -> StringBounds {
    let plain = many(unreserved());
    let any = many(
        ByteSet::range(0x21, 0x7E)
            .difference(ByteSet::single(b'/'))
            .difference(ByteSet::single(b'?'))
            .difference(ByteSet::single(b'#')),
    );
    let meet = |a: RegAst, b: RegAst| RegAst::Inter(Box::new(a), Box::new(b));
    let plain_or_empty = RegAst::Alt(vec![RegAst::Epsilon, plain.clone()]);
    let needs_encoding = Sfa::compile(
        &RegAst::Diff(Box::new(text.outer.clone()), Box::new(plain_or_empty)),
        max_states,
    )
    .is_ok_and(|rest| !rest.is_empty());
    let mut outer = vec![meet(text.outer, plain.clone())];
    if needs_encoding {
        outer.push(RegAst::Diff(Box::new(any), Box::new(plain.clone())));
    }
    let dots = RegAst::Alt(vec![RegAst::literal("."), RegAst::literal("..")]);
    StringBounds {
        inner: RegAst::Diff(Box::new(meet(text.inner, plain)), Box::new(dots)),
        outer: RegAst::Alt(outer),
    }
}

/// The request paths of an operation mounted under `base`.
pub(super) struct PathLanguage {
    /// Paths that are certainly requests of the operation.
    pub inner: Sfa,
    /// No other path is one.
    pub outer: Sfa,
}

pub(super) fn path_language(
    op: &Operation,
    table: &OperationTable,
    base: &str,
    max_states: usize,
) -> Result<PathLanguage, UncheckedReason> {
    let mut inner = vec![RegAst::literal(base)];
    let mut outer = vec![RegAst::literal(base)];
    if op.segments.is_empty() {
        inner.push(RegAst::literal("/"));
        outer.push(RegAst::literal("/"));
    }
    for seg in &op.segments {
        let bounds = match seg {
            // `{id}.json` is not split into its parts by the reader.
            Segment::Literal(text) if text.contains('{') => {
                segment(StringBounds::unknown(), max_states)
            }
            Segment::Literal(text) => {
                let literal = RegAst::literal(text);
                StringBounds {
                    inner: literal.clone(),
                    outer: literal,
                }
            }
            Segment::Param(name) => {
                let schema = op
                    .parameters
                    .iter()
                    .find(|p| p.location == ParamIn::Path && p.name == *name)
                    .map_or(SchemaExpr::Top, |p| parameter_schema(p, &table.schemas));
                let text = match schema {
                    SchemaExpr::Top => StringBounds::all(),
                    schema => text_bounds(&schema),
                };
                segment(text, max_states)
            }
        };
        inner.extend([RegAst::literal("/"), bounds.inner]);
        outer.extend([RegAst::literal("/"), bounds.outer]);
    }
    let raw_path = op.path.as_str();
    if raw_path.len() > 1 && raw_path.ends_with('/') {
        inner.push(RegAst::literal("/"));
        outer.push(RegAst::literal("/"));
    }
    Ok(PathLanguage {
        inner: Sfa::compile(&RegAst::Concat(inner), max_states)?,
        outer: Sfa::compile(&RegAst::Concat(outer), max_states)?,
    })
}

/// A text that is a valid value for `param`.
pub(super) fn sample_text(
    param: &Parameter,
    book: &SchemaBook,
    max_states: usize,
) -> Option<String> {
    let schema = parameter_schema(param, book);
    let preferred = JsonValue::from("value");
    if evaluate(&schema, &preferred) == Some(true) {
        return Some("value".to_string());
    }
    match generate_witness(&schema, max_states).ok()?? {
        JsonValue::String(text) => Some(text),
        scalar @ (JsonValue::Number(_) | JsonValue::Bool(_)) => Some(scalar.to_string()),
        _ => None,
    }
}

/// Path prefixes a document's operations may be mounted under.
pub(super) fn server_bases(table: &OperationTable) -> Vec<String> {
    let mut bases = vec![String::new()];
    for server in &table.servers {
        let path = match server.split_once("://") {
            Some((_, rest)) => rest.find('/').and_then(|at| rest.get(at..)).unwrap_or(""),
            None => server.as_str(),
        };
        let path = path.trim_end_matches('/');
        let plain = !path.contains(['{', '?', '#']) && (path.is_empty() || path.starts_with('/'));
        if plain && !bases.iter().any(|b| b == path) {
            bases.push(path.to_string());
        }
    }
    bases
}

/// Every path the operation's template matches, whatever its parameters allow.
pub(super) fn template_shape(
    op: &Operation,
    base: &str,
    max_states: usize,
) -> Result<Sfa, UncheckedReason> {
    let mut parts = vec![RegAst::literal(base)];
    for seg in &op.segments {
        parts.push(RegAst::literal("/"));
        parts.push(match seg {
            Segment::Literal(text) if !text.contains('{') => RegAst::literal(text),
            _ => many(ByteSet::range(0x21, 0x7E).difference(ByteSet::single(b'/'))),
        });
    }
    Sfa::compile(&RegAst::Concat(parts), max_states)
}
