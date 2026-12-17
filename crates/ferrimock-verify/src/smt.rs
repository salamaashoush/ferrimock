//! Optional subprocess SMT-LIB2 escape hatch (`cvc5` / `z3-noodler` / `z3`) for `Unchecked` residuals.
//!
//! Zero C++/FFI linking: communicates with an external SMT solver binary on `$PATH`
//! strictly via `tokio::process::Command` stdin/stdout pipes under a hard timeout.
//! When no solver binary is installed, returns [`SmtResult::SolverUnavailable`]
//! gracefully without failing or panicking.

use std::fmt::Write as _;
use std::io::ErrorKind;
use std::process::Stdio;
use std::time::Duration;

use regex_syntax::hir::{Class, Hir, HirKind, Look, Repetition};
use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};
use tokio::io::AsyncWriteExt as _;
use tokio::process::Command;

/// Supported external SMT-LIB2 solver binaries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SmtSolverKind {
    /// `cvc5` (strongest native `QF_S` / `QF_SLIA` string & regex solver).
    Cvc5,
    /// `z3-noodler` (specialized automata-based string solver fork of Z3).
    Z3Noodler,
    /// Upstream `z3`.
    Z3,
}

impl SmtSolverKind {
    /// Executable name expected on `$PATH`.
    #[must_use]
    pub const fn binary_name(self) -> &'static str {
        match self {
            Self::Cvc5 => "cvc5",
            Self::Z3Noodler => "z3-noodler",
            Self::Z3 => "z3",
        }
    }

    /// Standard CLI arguments to read SMT-LIB2 from stdin and produce models.
    #[must_use]
    pub const fn default_args(self) -> &'static [&'static str] {
        match self {
            Self::Cvc5 => &["--lang=smt2", "--produce-models"],
            Self::Z3Noodler | Self::Z3 => &["-in", "-smt2"],
        }
    }
}

/// A self-contained SMT-LIB2 verification query.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SmtQuery {
    /// SMT-LIB2 logic name (e.g. `"QF_SLIA"`, `"QF_S"`).
    pub logic: String,
    /// Symbol declarations (e.g. `"(declare-const s String)"`).
    pub declarations: Vec<String>,
    /// Assertions (e.g. `"(assert (str.in_re s (re.inter ...)))"`).
    pub assertions: Vec<String>,
}

impl SmtQuery {
    /// Render this query as a complete SMT-LIB2 script ready for solver stdin.
    #[must_use]
    pub fn to_smtlib2(&self) -> String {
        let mut script = String::new();
        let _ = writeln!(script, "(set-logic {})", self.logic);
        script.push_str("(set-option :produce-models true)\n");
        for decl in &self.declarations {
            script.push_str(decl);
            script.push('\n');
        }
        for assertion in &self.assertions {
            script.push_str(assertion);
            script.push('\n');
        }
        script.push_str("(check-sat)\n");
        script.push_str("(get-model)\n");
        script.push_str("(exit)\n");
        script
    }
}

/// Outcome of executing an [`SmtQuery`] against an external solver subprocess.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SmtResult {
    /// Satisfiable with parsed variable -> literal value assignments from `(get-model)`.
    Sat(FxHashMap<String, String>),
    /// Proved unsatisfiable (`unsat`).
    Unsat,
    /// Solver returned `unknown`, timed out, or emitted an error.
    Unknown(String),
    /// Solver executable was not found on `$PATH` or could not be spawned.
    SolverUnavailable(String),
}

/// Build an SMT-LIB2 `QF_SLIA` regex intersection query checking whether there
/// exists a string `s` matching BOTH `lhs_regex` and `rhs_regex`.
#[must_use]
pub fn build_regex_intersection_smt(lhs_regex: &str, rhs_regex: &str) -> SmtQuery {
    let lhs_re = regex_to_smt_re(lhs_regex);
    let rhs_re = regex_to_smt_re(rhs_regex);
    SmtQuery {
        logic: "QF_SLIA".to_string(),
        declarations: vec!["(declare-const s String)".to_string()],
        assertions: vec![format!(
            "(assert (str.in_re s (re.inter {lhs_re} {rhs_re})))"
        )],
    }
}

/// Execute `query` via `solver` subprocess over stdin/stdout pipes under a strict
/// wall-clock timeout of `timeout_ms` milliseconds.
pub async fn run_smt_query(solver: SmtSolverKind, query: &SmtQuery, timeout_ms: u64) -> SmtResult {
    run_smt_query_with_binary(solver.binary_name(), solver.default_args(), query, timeout_ms).await
}

/// Execute `query` against an explicit binary path/name and arguments.
pub async fn run_smt_query_with_binary(
    binary: &str,
    args: &[&str],
    query: &SmtQuery,
    timeout_ms: u64,
) -> SmtResult {
    let mut cmd = Command::new(binary);
    cmd.args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(err) if err.kind() == ErrorKind::NotFound => {
            return SmtResult::SolverUnavailable(format!(
                "SMT solver binary `{binary}` not found on PATH"
            ));
        }
        Err(err) => {
            return SmtResult::SolverUnavailable(format!(
                "failed to spawn SMT solver `{binary}`: {err}"
            ));
        }
    };

    let script = query.to_smtlib2();
    if let Some(mut stdin) = child.stdin.take() {
        if let Err(err) = stdin.write_all(script.as_bytes()).await {
            return SmtResult::Unknown(format!("failed to write query to `{binary}` stdin: {err}"));
        }
        let _ = stdin.shutdown().await;
    }

    let deadline = Duration::from_millis(timeout_ms.max(1));
    let output = match tokio::time::timeout(deadline, child.wait_with_output()).await {
        Ok(Ok(out)) => out,
        Ok(Err(err)) => {
            return SmtResult::Unknown(format!("error waiting for `{binary}`: {err}"));
        }
        Err(_) => {
            return SmtResult::Unknown(format!(
                "SMT solver `{binary}` timed out after {timeout_ms}ms"
            ));
        }
    };

    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    parse_smt_output(&stdout, &stderr)
}

/// Parse SMT-LIB2 solver stdout (`sat` + model / `unsat` / `unknown`).
#[must_use]
pub fn parse_smt_output(stdout: &str, stderr: &str) -> SmtResult {
    let first_line = stdout
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty());

    match first_line {
        Some("sat") => SmtResult::Sat(parse_smt_model(stdout)),
        Some("unsat") => SmtResult::Unsat,
        Some("unknown") => SmtResult::Unknown("solver returned unknown".to_string()),
        Some(other) => {
            if stderr.trim().is_empty() {
                SmtResult::Unknown(format!("unexpected solver output: {other}"))
            } else {
                SmtResult::Unknown(format!("{other} ({})", stderr.trim()))
            }
        }
        None => {
            if stderr.trim().is_empty() {
                SmtResult::Unknown("solver produced empty output".to_string())
            } else {
                SmtResult::Unknown(format!("solver produced no output: {}", stderr.trim()))
            }
        }
    }
}

/// Parse simple `(define-fun <name> () <sort> <value>)` entries from SMT-LIB2 model output.
fn parse_smt_model(stdout: &str) -> FxHashMap<String, String> {
    let mut model = FxHashMap::default();
    let mut rest = stdout;

    while let Some(pos) = rest.find("(define-fun ") {
        let Some(after) = rest.get(pos + "(define-fun ".len()..) else {
            break;
        };
        let mut tokens = after.split_whitespace();
        let Some(name) = tokens.next() else {
            break;
        };
        // Find `()` parameter list, then sort, then value up to matching `)`.
        if let Some(paren_pos) = after.find("()") {
            let Some(after_params) = after.get(paren_pos + 2..) else {
                break;
            };
            let trimmed = after_params.trim_start();
            // Skip sort token (e.g. `String`, `Int`, `Bool`).
            let after_sort = trimmed
                .find(char::is_whitespace)
                .and_then(|ws| trimmed.get(ws..))
                .map(str::trim_start);
            if let Some(val_start) = after_sort
                && let Some((val, consumed)) = extract_smt_value(val_start)
            {
                model.insert(name.to_string(), val);
                rest = val_start.get(consumed..).unwrap_or("");
                continue;
            }
        }
        rest = after;
    }

    model
}

fn extract_smt_value(input: &str) -> Option<(String, usize)> {
    let bytes = input.as_bytes();
    let first = *bytes.first()?;
    if first == b'"' {
        // SMT-LIB2 string literal: doubled quotes `""` represent a literal `"`.
        let mut out = String::new();
        let mut i = 1usize;
        while i < bytes.len() {
            if bytes.get(i) == Some(&b'"') {
                if bytes.get(i + 1) == Some(&b'"') {
                    out.push('"');
                    i += 2;
                    continue;
                }
                return Some((out, i + 1));
            }
            if let Some(ch) = input.get(i..)?.chars().next() {
                out.push(ch);
                i += ch.len_utf8();
            } else {
                break;
            }
        }
        return Some((out, input.len()));
    }

    if first == b'(' {
        let mut depth = 0usize;
        let mut end = 0usize;
        for (idx, ch) in input.char_indices() {
            match ch {
                '(' => depth += 1,
                ')' => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        end = idx + 1;
                        break;
                    }
                }
                _ => {}
            }
        }
        if end > 0 {
            return Some((input.get(..end)?.to_string(), end));
        }
    }

    // Bare atom up to whitespace or `)`.
    let end = input
        .find(|c: char| c.is_whitespace() || c == ')')
        .unwrap_or(input.len());
    Some((input.get(..end)?.to_string(), end))
}

// ---------------------------------------------------------------------------
// Regex -> SMT-LIB2 QF_S / QF_SLIA Translation
// ---------------------------------------------------------------------------

fn regex_to_smt_re(pattern: &str) -> String {
    let Ok(hir) = regex_syntax::Parser::new().parse(pattern) else {
        return format!("(str.to_re {})", smt_quote_str(pattern));
    };

    let (anchored_start, anchored_end, inner) = strip_outer_anchors(&hir);
    let core = hir_to_smt_re(inner);

    match (anchored_start, anchored_end) {
        (true, true) => core,
        (true, false) => format!("(re.++ {core} re.all)"),
        (false, true) => format!("(re.++ re.all {core})"),
        (false, false) => format!("(re.++ re.all {core} re.all)"),
    }
}

fn strip_outer_anchors(hir: &Hir) -> (bool, bool, Hir) {
    match hir.kind() {
        HirKind::Concat(parts) => {
            let mut slice = parts.as_slice();
            let mut start = false;
            let mut end = false;
            while let Some(first) = slice.first() {
                if matches!(first.kind(), HirKind::Look(Look::Start | Look::StartLF)) {
                    start = true;
                    slice = slice.get(1..).unwrap_or(&[]);
                } else {
                    break;
                }
            }
            while let Some(last) = slice.last() {
                if matches!(last.kind(), HirKind::Look(Look::End | Look::EndLF)) {
                    end = true;
                    slice = slice.get(..slice.len().saturating_sub(1)).unwrap_or(&[]);
                } else {
                    break;
                }
            }
            let inner = match slice {
                [] => Hir::empty(),
                [single] => single.clone(),
                many => Hir::concat(many.to_vec()),
            };
            (start, end, inner)
        }
        HirKind::Look(Look::Start | Look::StartLF) => (true, false, Hir::empty()),
        HirKind::Look(Look::End | Look::EndLF) => (false, true, Hir::empty()),
        _ => (false, false, hir.clone()),
    }
}

fn hir_to_smt_re(hir: Hir) -> String {
    match hir.into_kind() {
        HirKind::Empty | HirKind::Look(_) => "(str.to_re \"\")".to_string(),
        HirKind::Literal(lit) => match std::str::from_utf8(&lit.0) {
            Ok(s) => format!("(str.to_re {})", smt_quote_str(s)),
            Err(_) => "re.allchar".to_string(),
        },
        HirKind::Class(Class::Unicode(cls)) => {
            let ranges: Vec<String> = cls
                .iter()
                .map(|r| {
                    if r.start() == r.end() {
                        format!("(str.to_re {})", smt_quote_char(r.start()))
                    } else {
                        format!(
                            "(re.range {} {})",
                            smt_quote_char(r.start()),
                            smt_quote_char(r.end())
                        )
                    }
                })
                .collect();
            combine_re_union(&ranges)
        }
        HirKind::Class(Class::Bytes(cls)) => {
            let ranges: Vec<String> = cls
                .iter()
                .map(|r| {
                    let s = char::from(r.start());
                    let e = char::from(r.end());
                    if s == e {
                        format!("(str.to_re {})", smt_quote_char(s))
                    } else {
                        format!("(re.range {} {})", smt_quote_char(s), smt_quote_char(e))
                    }
                })
                .collect();
            combine_re_union(&ranges)
        }
        HirKind::Repetition(Repetition { min, max, sub, .. }) => {
            let inner = hir_to_smt_re(*sub);
            match (min, max) {
                (0, None) => format!("(re.* {inner})"),
                (1, None) => format!("(re.+ {inner})"),
                (0, Some(1)) => format!("(re.opt {inner})"),
                (lo, Some(hi)) => format!("((_ re.loop {lo} {hi}) {inner})"),
                (lo, None) => format!("(re.++ ((_ re.loop {lo} {lo}) {inner}) (re.* {inner}))"),
            }
        }
        HirKind::Capture(cap) => hir_to_smt_re(*cap.sub),
        HirKind::Concat(parts) => {
            let terms: Vec<String> = parts.into_iter().map(hir_to_smt_re).collect();
            match terms.as_slice() {
                [] => "(str.to_re \"\")".to_string(),
                [single] => single.clone(),
                many => format!("(re.++ {})", many.join(" ")),
            }
        }
        HirKind::Alternation(alts) => {
            let terms: Vec<String> = alts.into_iter().map(hir_to_smt_re).collect();
            combine_re_union(&terms)
        }
    }
}

fn combine_re_union(terms: &[String]) -> String {
    match terms {
        [] => "re.none".to_string(),
        [single] => single.clone(),
        many => format!("(re.union {})", many.join(" ")),
    }
}

fn smt_quote_char(ch: char) -> String {
    let mut buf = [0u8; 4];
    smt_quote_str(ch.encode_utf8(&mut buf))
}

fn smt_quote_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\"\""),
            c if c.is_ascii_graphic() || c == ' ' => out.push(c),
            c => {
                let _ = write!(out, "\\u{{{:x}}}", u32::from(c));
            }
        }
    }
    out.push('"');
    out
}
