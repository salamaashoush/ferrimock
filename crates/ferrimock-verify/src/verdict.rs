//! Shared formal verification verdicts, diagnostics, counterexamples, and configuration.
//!
//! Designed so static proofs (V1), timed state-machine verification (V2),
//! MCP/AI/trace oracles (V3), and linearizability/differential checks (V4)
//! emit uniform, self-verified findings and counterexamples.

use http::header::{HeaderName, HeaderValue};
use http::{HeaderMap, Method};
use lean_string::LeanString;
use rustc_hash::FxHashSet;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;

/// Formal verification outcome with an optional violation witness `W`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "status", content = "detail", rename_all = "snake_case")]
pub enum ProofVerdict<W> {
    /// Mathematically proved over the full domain (no counterexample exists).
    Proved,
    /// Violated with a concrete counterexample witness `W`.
    Violated(W),
    /// Verified up to a finite exploration bound without finding a violation.
    BoundedOk {
        depth: usize,
        states_explored: usize,
    },
    /// Verification could not decide the property; explicit reason reported.
    Unchecked(UncheckedReason),
}

impl<W> ProofVerdict<W> {
    /// Returns `true` if the verdict is [`ProofVerdict::Proved`].
    #[must_use]
    pub const fn is_proved(&self) -> bool {
        matches!(self, Self::Proved)
    }

    /// Returns `true` if the verdict is [`ProofVerdict::Violated`].
    #[must_use]
    pub const fn is_violated(&self) -> bool {
        matches!(self, Self::Violated(_))
    }

    /// Returns the witness if violated.
    #[must_use]
    pub const fn witness(&self) -> Option<&W> {
        match self {
            Self::Violated(w) => Some(w),
            Self::Proved | Self::BoundedOk { .. } | Self::Unchecked(_) => None,
        }
    }
}

/// Explicit reason a property could not be decided statically.
///
/// We never silently lie or swallow unsupported constructs; every undecidable
/// or budget-capped obligation surfaces an [`UncheckedReason`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, thiserror::Error)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum UncheckedReason {
    /// Mock uses a Rust or JS closure handler whose body cannot be inspected statically.
    #[error("mock `{mock_id}` uses an opaque closure handler")]
    OpaqueHandler { mock_id: LeanString },

    /// DFA subset or product construction exceeded the configured state cap.
    #[error("symbolic automaton exceeded state limit ({limit} states)")]
    AutomatonStateLimit { limit: usize },

    /// Regular expression uses a feature outside the regular byte-DFA fragment.
    #[error("unsupported regex feature: {0}")]
    UnsupportedRegexFeature(&'static str),

    /// JSON Schema uses a dynamic or non-algebraic keyword.
    #[error("unsupported JSON Schema keyword: {0}")]
    UnsupportedSchemaKeyword(&'static str),

    /// Combined raw byte regex and structural JSON body constraints could not be intersected.
    #[error("cross-domain JSON and raw byte-regex constraints cannot be intersected exactly")]
    CrossDomainJsonByteRegex,

    /// A mock is for forms with certain fields or files, which have no algebra yet.
    #[error("what `match.form` and `match.files` have in common with others is not worked out")]
    FormMatcher,

    /// Synthesized witness disagreed with the live `MockMatcher` runtime during self-verification.
    #[error("witness self-verification mismatch: {detail}")]
    WitnessVerificationMismatch { detail: String },

    /// The proved check of a result did not agree with whatever computed it.
    #[error("{what} could not be confirmed; this is a mistake in ferrimock")]
    ResultNotConfirmed { what: &'static str },

    /// Combinatorial subtraction or search budget was exhausted.
    #[error("verification budget exhausted: {detail}")]
    BudgetExhausted { detail: String },
}

/// Severity of a diagnostic finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DiagnosticSeverity {
    Error,
    Warning,
    Info,
}

impl DiagnosticSeverity {
    /// SARIF 2.1.0 level string (`error`, `warning`, `note`).
    #[must_use]
    pub const fn sarif_level(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Warning => "warning",
            Self::Info => "note",
        }
    }

    /// Lowercase text label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Error => "error",
            Self::Warning => "warning",
            Self::Info => "info",
        }
    }
}

impl fmt::Display for DiagnosticSeverity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Verification domain category for selecting and grouping checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CheckCategory {
    Routing,
    Contract,
    World,
    Machine,
    Invariant,
    Mcp,
    Ai,
    Trace,
    Differential,
    Linearizability,
    Conformance,
}

impl CheckCategory {
    /// Default offline verification categories enabled by [`CheckConfig::default`].
    pub const DEFAULT_STATIC: [Self; 6] = [
        Self::Routing,
        Self::Contract,
        Self::World,
        Self::Machine,
        Self::Invariant,
        Self::Mcp,
    ];

    /// Lowercase kebab-case label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Routing => "routing",
            Self::Contract => "contract",
            Self::World => "world",
            Self::Machine => "machine",
            Self::Invariant => "invariant",
            Self::Mcp => "mcp",
            Self::Ai => "ai",
            Self::Trace => "trace",
            Self::Differential => "differential",
            Self::Linearizability => "linearizability",
            Self::Conformance => "conformance",
        }
    }
}

impl fmt::Display for CheckCategory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Serializable verdict classification on a [`CheckFinding`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FindingVerdict {
    Proved,
    Violated,
    BoundedOk,
    Unchecked,
}

impl FindingVerdict {
    /// Human-readable label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Proved => "proved",
            Self::Violated => "violated",
            Self::BoundedOk => "bounded_ok",
            Self::Unchecked => "unchecked",
        }
    }
}

impl fmt::Display for FindingVerdict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A concrete HTTP request synthesized as a counterexample witness.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConcreteRequest {
    /// HTTP method (`GET`, `POST`, ...).
    pub method: String,
    /// Relative path + optional query string (e.g. `/v1/users/abc?page=1`) or full URL.
    pub url: String,
    /// Optional explicit host/authority (e.g. `api.example.com`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    /// HTTP request headers as `(name, value)` pairs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub headers: Vec<(String, String)>,
    /// Optional UTF-8 request body.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
}

impl ConcreteRequest {
    /// Build a simple concrete request with method and URL.
    #[must_use]
    pub fn new(method: impl Into<String>, url: impl Into<String>) -> Self {
        Self {
            method: method.into(),
            url: url.into(),
            host: None,
            headers: Vec::new(),
            body: None,
        }
    }

    /// Extract the URL scheme (`http`, `https`, `ws`, `wss`) when `url` is absolute.
    #[must_use]
    pub fn scheme(&self) -> Option<&str> {
        let (scheme, _) = self.url.split_once("://")?;
        if scheme.eq_ignore_ascii_case("http")
            || scheme.eq_ignore_ascii_case("https")
            || scheme.eq_ignore_ascii_case("ws")
            || scheme.eq_ignore_ascii_case("wss")
        {
            Some(scheme)
        } else {
            None
        }
    }

    /// Return this request with an explicit scheme embedded into `url`
    /// (e.g. `https://api.example.com:443/v1/items`).
    #[must_use]
    pub fn with_scheme(mut self, scheme: &str) -> Self {
        let scheme_lower = scheme.trim().to_ascii_lowercase();
        if let Some((_, rest)) = self.url.split_once("://") {
            self.url = format!("{scheme_lower}://{rest}");
        } else {
            let authority = self.host.as_deref().unwrap_or("127.0.0.1");
            if self.url.starts_with('/') {
                self.url = format!("{scheme_lower}://{authority}{}", self.url);
            } else {
                self.url = format!("{scheme_lower}://{authority}/{}", self.url);
            }
        }
        self
    }

    /// Split `url` into `(path, Option<query>)`, stripping any scheme+host prefix.
    #[must_use]
    pub fn path_and_query(&self) -> (&str, Option<&str>) {
        let without_fragment = self.url.split('#').next().unwrap_or(self.url.as_str());
        let (before_query, query) = match without_fragment.split_once('?') {
            Some((b, q)) => (b, (!q.is_empty()).then_some(q)),
            None => (without_fragment, None),
        };
        let path = if let Some((_, rest)) = before_query.split_once("://") {
            match rest.find('/') {
                Some(idx) => rest.get(idx..).unwrap_or("/"),
                None => "/",
            }
        } else if before_query.is_empty() {
            "/"
        } else {
            before_query
        };
        (path, query)
    }

    /// Parse the HTTP method (falling back to `GET` only if invalid).
    #[must_use]
    pub fn http_method(&self) -> Option<Method> {
        Method::from_str(&self.method).ok()
    }

    /// Build an [`http::HeaderMap`] including the explicit `Host` header if set.
    #[must_use]
    pub fn to_header_map(&self) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in &self.headers {
            let lower = name.to_ascii_lowercase();
            if let (Ok(hn), Ok(hv)) = (
                HeaderName::from_bytes(lower.as_bytes()),
                HeaderValue::from_str(value),
            ) {
                map.append(hn, hv);
            }
        }
        if let Some(ref host) = self.host
            && !map.contains_key(http::header::HOST)
            && let Ok(hv) = HeaderValue::from_str(host)
        {
            map.insert(http::header::HOST, hv);
        }
        map
    }

    /// Resolve a full URL for external repro tools (`curl`, `vitest`, HAR) given a base URL.
    #[must_use]
    pub fn full_url(&self, base_url: Option<&str>) -> String {
        if self.url.contains("://") {
            return self.url.clone();
        }
        let origin = if let Some(base) = base_url {
            base.trim_end_matches('/').to_string()
        } else if let Some(ref host) = self.host {
            format!("https://{host}")
        } else {
            "http://127.0.0.1:8080".to_string()
        };
        if self.url.starts_with('/') {
            format!("{origin}{}", self.url)
        } else {
            format!("{origin}/{}", self.url)
        }
    }
}

/// One step in a concrete counterexample trace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TraceStep {
    /// Concrete HTTP request issued at this step.
    pub request: ConcreteRequest,
    /// Optional simulated clock advance in milliseconds before this step (for timed machines).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub advance_clock_ms: Option<u64>,
    /// What was expected at this step.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_note: Option<String>,
    /// What actually happened at this step.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actual_note: Option<String>,
}

/// A concrete, reproducible counterexample (single-step witness or multi-step trace/lasso).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Counterexample {
    /// Human-readable one-line summary of the counterexample.
    pub summary: String,
    /// Ordered sequence of concrete request steps.
    pub steps: Vec<TraceStep>,
    /// Optional starting index of a repeating cycle (for liveness lassos in V2+).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loop_start: Option<usize>,
    /// `true` when executed against `ferrimock`'s own runtime matcher/validator to prove zero false positives.
    pub self_verified: bool,
    /// Optional ASCII timeline diagram for multi-step or concurrent counterexamples.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeline_ascii: Option<String>,
    /// A shell script that replays the steps, for runs that depend on values the
    /// server hands out, such as the identifier of what was created.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub script: Option<String>,
}

impl Counterexample {
    /// Build a single-request counterexample.
    #[must_use]
    pub fn single(
        summary: impl Into<String>,
        request: ConcreteRequest,
        expected_note: Option<String>,
        actual_note: Option<String>,
        self_verified: bool,
    ) -> Self {
        Self {
            summary: summary.into(),
            steps: vec![TraceStep {
                request,
                advance_clock_ms: None,
                expected_note,
                actual_note,
            }],
            loop_start: None,
            self_verified,
            timeline_ascii: None,
            script: None,
        }
    }
}

/// A single diagnostic finding produced by [`crate::Verifier`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CheckFinding {
    /// Stable diagnostic code (e.g. `V001`, `V010`, `V020`, `U001`).
    pub code: String,
    /// Stable kebab-case rule name (for `--accept <rule>` and SARIF `ruleId`).
    pub rule: String,
    /// High-level verification domain category.
    pub category: CheckCategory,
    /// Diagnostic severity.
    pub severity: DiagnosticSeverity,
    /// Formal verdict classification.
    pub verdict: FindingVerdict,
    /// Subject identifier (mock ID, operation ID, entity/field name, etc.).
    pub subject: String,
    /// Human-readable explanation of the finding.
    pub message: String,
    /// Optional source file path or location hint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<String>,
    /// Optional actionable fix suggestion.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fix_hint: Option<String>,
    /// Optional concrete reproducible counterexample.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub counterexample: Option<Counterexample>,
}

/// Configuration controlling verification rules, state budgets, and rule acceptance.
#[derive(Debug, Clone)]
pub struct CheckConfig {
    /// Verification categories to run (default: all static rules `[Routing, Contract, World]`).
    pub rules: Vec<CheckCategory>,
    /// Maximum exploration depth for bounded state-space checks (default: 12).
    pub max_depth: usize,
    /// Maximum DFA / state-space states before returning `Unchecked(AutomatonStateLimit)` (default: 16_384).
    pub max_states: usize,
    /// Rules explicitly accepted by the caller (`--accept <rule>`), either by rule name or code.
    pub accepted_rules: FxHashSet<String>,
    /// When `true`, warnings do not fail `CheckReport::is_ok()` (only unaccepted `Error` violations fail).
    pub lenient: bool,
    /// When `true`, any unaccepted `Unchecked` finding fails [`CheckReport::is_ok`](crate::CheckReport::is_ok).
    pub deny_unchecked: bool,
}

impl Default for CheckConfig {
    fn default() -> Self {
        Self {
            rules: CheckCategory::DEFAULT_STATIC.to_vec(),
            max_depth: 12,
            max_states: 16_384,
            accepted_rules: FxHashSet::default(),
            lenient: false,
            deny_unchecked: false,
        }
    }
}

impl CheckConfig {
    /// Returns `true` if `category` is enabled in this config.
    #[must_use]
    pub fn includes(&self, category: CheckCategory) -> bool {
        self.rules.contains(&category)
    }

    /// Returns `true` if a finding's rule or code has been accepted via `accepted_rules`.
    #[must_use]
    pub fn is_accepted(&self, finding: &CheckFinding) -> bool {
        self.accepted_rules.contains(&finding.rule) || self.accepted_rules.contains(&finding.code)
    }

    /// Accept a rule by kebab-case name or diagnostic code.
    #[must_use]
    pub fn accept_rule(mut self, rule_or_code: impl Into<String>) -> Self {
        self.accepted_rules.insert(rule_or_code.into());
        self
    }

    /// Set lenient mode (warnings do not fail `CheckReport::is_ok()`).
    #[must_use]
    pub const fn with_lenient(mut self, lenient: bool) -> Self {
        self.lenient = lenient;
        self
    }

    /// Fail on obligations that could not be decided.
    #[must_use]
    pub const fn with_deny_unchecked(mut self, deny_unchecked: bool) -> Self {
        self.deny_unchecked = deny_unchecked;
        self
    }

    /// Set maximum automaton / exploration state cap.
    #[must_use]
    pub const fn with_max_states(mut self, max_states: usize) -> Self {
        self.max_states = max_states;
        self
    }

    /// Restrict verification to specific categories.
    #[must_use]
    pub fn with_rules(mut self, rules: Vec<CheckCategory>) -> Self {
        self.rules = rules;
        self
    }
}
