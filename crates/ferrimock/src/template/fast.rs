//! 3-tier compiled fast-path template engine.
//!
//! Compiles common mock response templates (`Literal`, or simple `{{ ... }}`
//! interpolation of `captures.*`, `query.*`, `headers.*`, `vars.*`, `method`,
//! `path`, `uri`, `now()`, and built-in `fake_*()` generators with literal
//! arguments) into a flat `Arc<[TemplateSegment]>` bytecode evaluated directly
//! against borrowed HTTP request parts — skipping `RequestContext`,
//! `tera::Context`, and the Tera VM completely.
//!
//! Any template using Tera control flow (`{%`), comments (`{#`), filters (`|`),
//! expressions, `body`/`body_json`, `store_*`, `machine_*`, `entity_*`, or
//! plugins transparently falls back to the cached Tera engine.

use super::fake_data::{Args, Generator};
use crate::core::prehashed::BuildPrehashed;
use http::HeaderMap;
use lru::LruCache;
use rustc_hash::FxHashMap;
use serde_json::Value;
use std::cell::RefCell;
use std::fmt::Write as _;
use std::num::NonZeroUsize;
use std::sync::Arc;

const FAST_CACHE_CAPACITY: usize = 512;
const FAST_CACHE_CAPACITY_NZ: NonZeroUsize = match NonZeroUsize::new(FAST_CACHE_CAPACITY) {
    Some(v) => v,
    None => panic!("FAST_CACHE_CAPACITY must be non-zero"),
};

/// One compiled instruction in a [`FastTemplate`].
#[derive(Clone)]
pub enum TemplateSegment {
    Literal(Box<str>),
    Method,
    Uri,
    Path,
    Capture(Box<str>, Written),
    Query(Box<str>, Written),
    Header(Box<str>),
    Var(Box<str>),
    NowUtc,
    Fake { func: Generator, args: Args },
}

/// How a value of the request is written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Written {
    Plain,
    /// `| json_encode`
    Text,
    /// `| json_value`
    Json,
}

impl Written {
    fn push(self, value: &str, out: &mut String) {
        match self {
            Self::Plain => out.push_str(value),
            Self::Text => out.push_str(&serde_json::Value::from(value).to_string()),
            Self::Json => out.push_str(&super::functions::json_value_of(value)),
        }
    }
}

/// Pre-compiled template plan cached per thread by template hash.
#[derive(Clone)]
pub enum CompiledPlan {
    /// No template syntax at all — emit exact bytes with zero rendering.
    Literal {
        bytes: bytes::Bytes,
        may_produce_base64: bool,
        may_be_envelope: bool,
    },
    /// Flat segment plan evaluated without `RequestContext` or Tera.
    Fast {
        segments: Arc<[TemplateSegment]>,
        estimated_len: usize,
        may_produce_base64: bool,
        may_be_envelope: bool,
    },
    /// Requires full Tera evaluation.
    UseTera {
        may_produce_base64: bool,
        may_be_envelope: bool,
    },
}

/// Result of attempting a fast-path render without building a `RequestContext`.
pub enum FastRenderOutcome {
    /// Rendered completely on Tier 1 (`Literal`) or Tier 2 (`Fast`).
    Rendered {
        output: bytes::Bytes,
        may_produce_base64: bool,
        may_be_envelope: bool,
    },
    /// Needs full Tera evaluation (carrying load-time hints).
    FallbackToTera {
        may_produce_base64: bool,
        may_be_envelope: bool,
    },
}

thread_local! {
    static FAST_CACHE: RefCell<LruCache<u64, CompiledPlan, BuildPrehashed>> = RefCell::new(
        LruCache::with_hasher(FAST_CACHE_CAPACITY_NZ, BuildPrehashed::default())
    );
}

/// Whether a template can give a file, which its generators make as base64.
///
/// Other output is never decoded: `pong` and most ids of four, eight or twelve
/// characters are base64 as well.
fn template_may_produce_base64(template: &str) -> bool {
    [
        "fake_pdf(",
        "fake_png(",
        "fake_jpeg(",
        "fake_image",
        "fake_file(",
        "fake_document(",
        "fake_placeholder(",
        "fake_avatar(",
    ]
    .iter()
    .any(|generator| template.contains(generator))
}

/// Determine at compile time whether a template could produce a structured
/// response envelope (`{"status": ..., "headers": ..., "body": ...}`).
fn template_may_be_envelope(template: &str) -> bool {
    let trimmed = template.trim_start();
    if trimmed.starts_with("{{") || trimmed.starts_with("{%") {
        return true;
    }
    if !trimmed.starts_with('{') {
        return false;
    }
    // Check if the first top-level JSON key is a literal string outside the
    // envelope key set (`status`, `headers`, `body`). If so, no rendered output
    // can ever be a response envelope.
    let bytes = trimmed.as_bytes();
    let mut i = 1usize;
    while bytes.get(i).is_some_and(u8::is_ascii_whitespace) {
        i += 1;
    }
    if bytes.get(i) == Some(&b'"') {
        let key_start = i + 1;
        let mut j = key_start;
        let mut dynamic_or_escaped = false;
        while let Some(&b) = bytes.get(j) {
            if b == b'"' {
                break;
            }
            if b == b'\\' || b == b'{' {
                dynamic_or_escaped = true;
                break;
            }
            j += 1;
        }
        if !dynamic_or_escaped
            && bytes.get(j) == Some(&b'"')
            && let Some(first_key) = trimmed.get(key_start..j)
            && !matches!(first_key, "status" | "headers" | "body")
        {
            return false;
        }
    }
    template.contains("\"status\"")
        || template.contains("\"headers\"")
        || template.contains("\"body\"")
        || template.contains("{%")
}

/// Compile a template string into Tier 1 (`Literal`), Tier 2 (`Fast`), or Tier 3 (`UseTera`).
pub fn compile_plan(template: &str) -> CompiledPlan {
    let may_produce_base64 = template_may_produce_base64(template);
    let may_be_envelope = template_may_be_envelope(template);

    // Quick check: no Tera delimiters at all => Tier 1 Literal!
    if !template.contains("{{") && !template.contains("{%") && !template.contains("{#") {
        return CompiledPlan::Literal {
            bytes: bytes::Bytes::copy_from_slice(template.as_bytes()),
            may_produce_base64,
            may_be_envelope,
        };
    }

    // Any control flow, comments, or whitespace-trimming tags (`{{-`, `-}}`) => Tera.
    if template.contains("{%")
        || template.contains("{#")
        || template.contains("{{-")
        || template.contains("-}}")
    {
        return CompiledPlan::UseTera {
            may_produce_base64,
            may_be_envelope,
        };
    }

    let mut segments = Vec::new();
    let mut rest = template;
    let mut estimated_len = template.len();

    while let Some(open) = rest.find("{{") {
        let Some((lit, after_open)) = rest.split_at_checked(open) else {
            return CompiledPlan::UseTera {
                may_produce_base64,
                may_be_envelope,
            };
        };
        if !lit.is_empty() {
            segments.push(TemplateSegment::Literal(lit.into()));
        }
        let Some(after_delim) = after_open.strip_prefix("{{") else {
            return CompiledPlan::UseTera {
                may_produce_base64,
                may_be_envelope,
            };
        };
        let Some(close) = after_delim.find("}}") else {
            // Unclosed tag: let Tera produce the detailed syntax error.
            return CompiledPlan::UseTera {
                may_produce_base64,
                may_be_envelope,
            };
        };
        let Some((expr, after_close)) = after_delim.split_at_checked(close) else {
            return CompiledPlan::UseTera {
                may_produce_base64,
                may_be_envelope,
            };
        };
        let Some(seg) = parse_fast_expr(expr.trim()) else {
            return CompiledPlan::UseTera {
                may_produce_base64,
                may_be_envelope,
            };
        };
        estimated_len += 24;
        segments.push(seg);
        let Some(next_rest) = after_close.strip_prefix("}}") else {
            return CompiledPlan::UseTera {
                may_produce_base64,
                may_be_envelope,
            };
        };
        rest = next_rest;
    }

    if !rest.is_empty() {
        segments.push(TemplateSegment::Literal(rest.into()));
    }

    CompiledPlan::Fast {
        segments: Arc::from(segments),
        estimated_len,
        may_produce_base64,
        may_be_envelope,
    }
}

fn is_ident(s: &str) -> bool {
    !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Parse one trimmed `{{ expr }}` expression into a [`TemplateSegment`].
fn parse_fast_expr(expr: &str) -> Option<TemplateSegment> {
    let (expr, written) = if let Some(expr) = expr.strip_suffix("| json_encode") {
        (expr.trim_end(), Written::Text)
    } else if let Some(expr) = expr.strip_suffix("| json_value") {
        (expr.trim_end(), Written::Json)
    } else {
        (expr, Written::Plain)
    };
    if expr.is_empty() || expr.contains('|') || expr.contains('~') {
        return None;
    }
    if written != Written::Plain && !expr.starts_with("captures.") && !expr.starts_with("query.") {
        return None;
    }

    match expr {
        "method" => return Some(TemplateSegment::Method),
        "uri" => return Some(TemplateSegment::Uri),
        "path" => return Some(TemplateSegment::Path),
        "now()" | "now(utc=true)" => return Some(TemplateSegment::NowUtc),
        _ => {}
    }

    // Simple dotted variable access: captures.x, query.x, headers.x, vars.x
    if let Some((ns, key)) = expr.split_once('.')
        && !key.contains('.')
        && !key.contains('(')
        && is_ident(key)
    {
        return match ns {
            "captures" => Some(TemplateSegment::Capture(key.into(), written)),
            "query" => Some(TemplateSegment::Query(key.into(), written)),
            "headers" => Some(TemplateSegment::Header(key.to_ascii_lowercase().into())),
            "vars" => Some(TemplateSegment::Var(key.into())),
            _ => None,
        };
    }

    // Function call: `name()` or `name(k1=v1, k2=v2)`
    let (name, args_part) = expr.split_once('(')?;
    let name = name.trim();
    let args_str = args_part.strip_suffix(')')?.trim();
    if name == "fake_array" {
        // Returns JSON array; defer to Tera for exact Tera sequence formatting.
        return None;
    }
    let func = super::fake_data::generator(name)?;
    let args = parse_literal_kwargs(args_str)?;
    Some(TemplateSegment::Fake { func, args })
}

/// Parse simple comma-separated `key=literal` kwargs (`int`, `float`, `bool`, `"str"`/`'str'`).
fn parse_literal_kwargs(raw: &str) -> Option<Args> {
    if raw.is_empty() {
        return Some(Args::default());
    }

    let mut args = Args::new();
    let bytes = raw.as_bytes();
    let mut i = 0usize;

    while i < bytes.len() {
        // Skip whitespace and commas
        while i < bytes.len()
            && (bytes
                .get(i)
                .copied()
                .is_some_and(|b| b.is_ascii_whitespace() || b == b','))
        {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }

        // Parse key
        let key_start = i;
        while i < bytes.len()
            && bytes
                .get(i)
                .copied()
                .is_some_and(|b| b.is_ascii_alphanumeric() || b == b'_')
        {
            i += 1;
        }
        let key = raw.get(key_start..i)?;
        if key.is_empty() {
            return None;
        }

        // Skip whitespace and require '='
        while i < bytes.len()
            && bytes
                .get(i)
                .copied()
                .is_some_and(|b| b.is_ascii_whitespace())
        {
            i += 1;
        }
        if bytes.get(i).copied() != Some(b'=') {
            return None;
        }
        i += 1;
        while i < bytes.len()
            && bytes
                .get(i)
                .copied()
                .is_some_and(|b| b.is_ascii_whitespace())
        {
            i += 1;
        }

        // Parse literal value
        let first = *bytes.get(i)?;
        let value = if first == b'"' || first == b'\'' {
            let quote = first;
            i += 1;
            let val_start = i;
            let mut has_escape = false;
            while i < bytes.len() {
                let b = *bytes.get(i)?;
                if b == b'\\' {
                    has_escape = true;
                    i += 2;
                    continue;
                }
                if b == quote {
                    break;
                }
                i += 1;
            }
            if bytes.get(i).copied() != Some(quote) {
                return None;
            }
            if has_escape {
                // Defer escaped string literals to Tera
                return None;
            }
            let s = raw.get(val_start..i)?;
            i += 1;
            Value::String(s.to_string())
        } else {
            let val_start = i;
            while i < bytes.len()
                && bytes
                    .get(i)
                    .copied()
                    .is_some_and(|b| b != b',' && !b.is_ascii_whitespace())
            {
                i += 1;
            }
            let token = raw.get(val_start..i)?;
            if token == "true" {
                Value::Bool(true)
            } else if token == "false" {
                Value::Bool(false)
            } else if let Ok(n) = token.parse::<i64>() {
                Value::from(n)
            } else if let Ok(f) = token.parse::<f64>() {
                Value::from(f)
            } else {
                // Variable reference or complex expression -> defer to Tera
                return None;
            }
        };

        args.insert(key.to_string(), value);
    }

    Some(args)
}

/// Find a query parameter value without allocating a `FxHashMap`.
fn find_query_param<'a>(query: Option<&'a str>, target: &str) -> Option<std::borrow::Cow<'a, str>> {
    let q = query?;
    for pair in q.split('&') {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        if crate::types::decode_query_part(key) == target {
            return Some(crate::types::decode_query_part(value));
        }
    }
    None
}

/// Write a `serde_json::Value` into `out` matching Tera's plain scalar formatting.
/// Returns `false` if the value is a composite JSON array/object (defer to Tera).
fn write_json_scalar(out: &mut String, val: &Value) -> bool {
    match val {
        Value::Null => true,
        Value::Bool(b) => {
            out.push_str(if *b { "true" } else { "false" });
            true
        }
        Value::Number(n) => {
            let _ = write!(out, "{n}");
            true
        }
        Value::String(s) => {
            out.push_str(s);
            true
        }
        Value::Array(_) | Value::Object(_) => false,
    }
}

/// Attempt Tier 1 / Tier 2 rendering directly from borrowed request parts.
#[allow(clippy::too_many_arguments)]
pub fn try_render_fast(
    template: &str,
    hash: u64,
    method: &str,
    uri: &str,
    query: Option<&str>,
    headers: &HeaderMap,
    captures: &FxHashMap<String, String>,
    vars: Option<&serde_json::Map<String, Value>>,
    mock_id: Option<&str>,
) -> FastRenderOutcome {
    let plan = FAST_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        if let Some(existing) = cache.get(&hash) {
            existing.clone()
        } else {
            let compiled = compile_plan(template);
            cache.put(hash, compiled.clone());
            compiled
        }
    });

    match plan {
        CompiledPlan::Literal {
            bytes,
            may_produce_base64,
            may_be_envelope,
        } => FastRenderOutcome::Rendered {
            output: bytes,
            may_produce_base64,
            may_be_envelope,
        },
        CompiledPlan::UseTera {
            may_produce_base64,
            may_be_envelope,
        } => FastRenderOutcome::FallbackToTera {
            may_produce_base64,
            may_be_envelope,
        },
        CompiledPlan::Fast {
            segments,
            estimated_len,
            may_produce_base64,
            may_be_envelope,
        } => {
            let _seeded = crate::fake_data::rng::scope(mock_id.unwrap_or("<anonymous>"));
            let mut out = String::with_capacity(estimated_len);
            let path = uri.split('?').next().unwrap_or_default();

            for seg in segments.iter() {
                match seg {
                    TemplateSegment::Literal(s) => out.push_str(s),
                    TemplateSegment::Method => out.push_str(method),
                    TemplateSegment::Uri => {
                        out.push_str(uri);
                        if let Some(query) = query.filter(|_| !uri.contains('?')) {
                            out.push('?');
                            out.push_str(query);
                        }
                    }
                    TemplateSegment::Path => out.push_str(path),
                    TemplateSegment::Capture(key, written) => {
                        let direct = captures.get(key.as_ref());
                        let value = direct.or_else(|| {
                            // Support repeatable-param `__rp{key}` markers identically to Tera
                            let prefixed =
                                format!("{}{}", crate::types::REPEAT_CAPTURE_PREFIX, key);
                            captures.get(&prefixed)
                        });
                        let Some(v) = value else {
                            return FastRenderOutcome::FallbackToTera {
                                may_produce_base64,
                                may_be_envelope,
                            };
                        };
                        written.push(&crate::types::decode_path_part(v), &mut out);
                    }
                    TemplateSegment::Query(key, written) => {
                        let Some(v) = find_query_param(query, key) else {
                            return FastRenderOutcome::FallbackToTera {
                                may_produce_base64,
                                may_be_envelope,
                            };
                        };
                        written.push(&v, &mut out);
                    }
                    TemplateSegment::Header(key) => {
                        let Some(v) = headers.get(key.as_ref()).and_then(|hv| hv.to_str().ok())
                        else {
                            return FastRenderOutcome::FallbackToTera {
                                may_produce_base64,
                                may_be_envelope,
                            };
                        };
                        out.push_str(v);
                    }
                    TemplateSegment::Var(key) => {
                        let Some(v) = vars.and_then(|m| m.get(key.as_ref())) else {
                            return FastRenderOutcome::FallbackToTera {
                                may_produce_base64,
                                may_be_envelope,
                            };
                        };
                        if !write_json_scalar(&mut out, v) {
                            return FastRenderOutcome::FallbackToTera {
                                may_produce_base64,
                                may_be_envelope,
                            };
                        }
                    }
                    TemplateSegment::NowUtc => {
                        out.push_str(&crate::rfc3339::with_utc_offset(jiff::Timestamp::now()));
                    }
                    TemplateSegment::Fake { func, args } => {
                        let Ok(val) = func(args) else {
                            return FastRenderOutcome::FallbackToTera {
                                may_produce_base64,
                                may_be_envelope,
                            };
                        };
                        if !write_json_scalar(&mut out, &val) {
                            return FastRenderOutcome::FallbackToTera {
                                may_produce_base64,
                                may_be_envelope,
                            };
                        }
                    }
                }
            }

            FastRenderOutcome::Rendered {
                output: bytes::Bytes::from(out),
                may_produce_base64,
                may_be_envelope,
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    /// One that is not recognised answers with the text of a file.
    #[test]
    #[cfg(feature = "fake-media")]
    fn every_generator_of_a_file_is_known() {
        use base64::Engine as _;
        for (name, generate) in crate::template::fake_data::registry() {
            let args = [
                ("text", "x"),
                ("initials", "AB"),
                ("seed", "x"),
                ("type", "word"),
            ];
            let args = args
                .map(|(key, value)| (key.to_owned(), value.into()))
                .into();
            let Ok(serde_json::Value::String(text)) = generate(&args) else {
                continue;
            };
            let bytes = base64::engine::general_purpose::STANDARD.decode(text);
            let is_file = bytes.is_ok_and(|bytes| {
                let starts: [&[u8]; 3] = [b"%PDF", b"\x89PNG", b"\xff\xd8\xff"];
                starts.iter().any(|start| bytes.starts_with(start))
            });
            let template = format!("{{{{ {name}() }}}}");
            assert_eq!(template_may_produce_base64(&template), is_file, "{name}");
        }
    }

    #[test]
    fn compiles_literal_fast_and_tera_tiers() {
        assert!(matches!(
            compile_plan(r#"{"ok":true}"#),
            CompiledPlan::Literal {
                may_produce_base64: false,
                may_be_envelope: false,
                ..
            }
        ));
        assert!(matches!(
            compile_plan(r#"{"id":"{{ captures.id }}","n":{{ fake_number(min=1, max=10) }}}"#),
            CompiledPlan::Fast {
                may_produce_base64: false,
                may_be_envelope: false,
                ..
            }
        ));
        assert!(matches!(
            compile_plan(r"{% if true %}hi{% endif %}"),
            CompiledPlan::UseTera { .. }
        ));
        assert!(matches!(
            compile_plan(r"{{ captures.name | upper }}"),
            CompiledPlan::UseTera { .. }
        ));
    }

    /// Fast-path rendering skips `RequestContext`, `tera::Context`, and Tera.
    #[test]
    fn fast_render_matches_expected_output() {
        let tpl = r#"{"id":"{{ captures.id }}","page":"{{ query.page }}","env":"{{ vars.env }}","method":"{{ method }}"}"#;
        let hash = super::super::hash_template(tpl);
        let mut caps = FxHashMap::default();
        caps.insert("id".to_string(), "42".to_string());
        let mut vars = serde_json::Map::new();
        vars.insert("env".to_string(), Value::String("prod".to_string()));
        let headers = HeaderMap::new();

        let outcome = try_render_fast(
            tpl,
            hash,
            "GET",
            "/users/42",
            Some("page=3&sort=asc"),
            &headers,
            &caps,
            Some(&vars),
            None,
        );
        match outcome {
            FastRenderOutcome::Rendered { output, .. } => {
                assert_eq!(
                    output.as_ref(),
                    br#"{"id":"42","page":"3","env":"prod","method":"GET"}"#
                );
            }
            FastRenderOutcome::FallbackToTera { .. } => panic!("expected fast render"),
        }
    }
}
