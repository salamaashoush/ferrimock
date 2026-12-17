//! First-class AI / LLM request matcher.
//!
//! Compiles under the base `engine` feature and evaluates incoming LLM requests
//! through [`crate::ai::request::AiRequestInfo`] so the same declarative matcher
//! works uniformly across OpenAI Chat, OpenAI Responses, Anthropic Messages, and
//! Google Gemini.

use globset::{Glob, GlobMatcher};
use regex::Regex;
use serde_json::Value;

use crate::ai::request::AiRequestInfo;
use crate::config::ai::AiProtocol;

/// String pattern for exact, glob (`*`/`?`), or regex (`~...`) AI fields
/// (`model`, `tool_result`).
#[derive(Debug, Clone)]
pub enum AiStringPattern {
    Exact(String),
    Glob(GlobMatcher),
    Regex(Regex),
}

impl AiStringPattern {
    /// Parse a string pattern (`~regex`, `*`/`?` glob, or exact match).
    pub fn parse(raw: &str) -> crate::Result<Self> {
        if let Some(re_str) = raw.strip_prefix('~') {
            let re = Regex::new(re_str)
                .map_err(|e| crate::mp_err!("Invalid AI regex pattern '{raw}': {e}"))?;
            return Ok(Self::Regex(re));
        }
        if raw.contains('*') || raw.contains('?') {
            let glob = Glob::new(raw)
                .map_err(|e| crate::mp_err!("Invalid AI glob pattern '{raw}': {e}"))?;
            return Ok(Self::Glob(glob.compile_matcher()));
        }
        Ok(Self::Exact(raw.to_string()))
    }

    #[must_use]
    pub fn matches(&self, value: &str) -> bool {
        match self {
            Self::Exact(expected) => value == expected,
            Self::Glob(glob) => glob.is_match(value),
            Self::Regex(re) => re.is_match(value),
        }
    }

    #[must_use]
    pub fn describe(&self) -> String {
        match self {
            Self::Exact(s) => format!("\"{s}\""),
            Self::Glob(g) => format!("glob \"{}\"", g.glob().glob()),
            Self::Regex(re) => format!("regex \"{}\"", re.as_str()),
        }
    }
}

/// Text pattern for `prompt` and `system` matching:
/// - `~<regex>` -> regex match
/// - `=<exact>` -> exact string match
/// - plain string -> case-insensitive substring contains
#[derive(Debug, Clone)]
pub enum AiTextPattern {
    Contains(String),
    Exact(String),
    Regex(Regex),
}

impl AiTextPattern {
    /// Parse a prompt/system text pattern.
    pub fn parse(raw: &str) -> crate::Result<Self> {
        if let Some(re_str) = raw.strip_prefix('~') {
            let re = Regex::new(re_str)
                .map_err(|e| crate::mp_err!("Invalid AI text regex '{raw}': {e}"))?;
            return Ok(Self::Regex(re));
        }
        if let Some(exact) = raw.strip_prefix('=') {
            return Ok(Self::Exact(exact.to_string()));
        }
        Ok(Self::Contains(raw.to_string()))
    }

    #[must_use]
    pub fn matches(&self, text: &str) -> bool {
        match self {
            Self::Contains(needle) => text
                .to_ascii_lowercase()
                .contains(&needle.to_ascii_lowercase()),
            Self::Exact(expected) => text == expected,
            Self::Regex(re) => re.is_match(text),
        }
    }

    #[must_use]
    pub fn describe(&self) -> String {
        match self {
            Self::Contains(s) => format!("contains \"{s}\""),
            Self::Exact(s) => format!("exact \"{s}\""),
            Self::Regex(re) => format!("regex \"{}\"", re.as_str()),
        }
    }
}

/// First-class AI / LLM request matcher.
#[derive(Debug, Clone, Default)]
pub struct AiMatcher {
    /// Optional wire protocol constraint.
    pub protocol: Option<AiProtocol>,
    /// Model name matcher (`"gpt-4o"`, `"gpt-4*"`, `"~^claude-"`).
    pub model: Option<AiStringPattern>,
    /// Last user prompt text matcher (case-insensitive substring, `=exact`, or `~regex`).
    pub prompt: Option<AiTextPattern>,
    /// System / developer instruction matcher.
    pub system: Option<AiTextPattern>,
    /// Match a request carrying a tool result for a tool name matching this pattern.
    pub tool_result: Option<AiStringPattern>,
    /// Match whether the conversation contains any tool result (`true` or `false`).
    pub has_tool_result: Option<bool>,
    /// Match whether streaming was requested (`true` or `false`).
    pub stream: Option<bool>,
}

impl AiMatcher {
    /// Evaluate this matcher against an incoming HTTP request.
    #[must_use]
    pub fn matches(&self, path: &str, query: Option<&str>, parsed_json: Option<&Value>) -> bool {
        let info = AiRequestInfo::extract(path, query, parsed_json);
        self.matches_info(&info)
    }

    /// Evaluate against an already-extracted [`AiRequestInfo`].
    #[must_use]
    pub fn matches_info(&self, info: &AiRequestInfo) -> bool {
        if let Some(expected_proto) = self.protocol
            && info.inferred_protocol != Some(expected_proto)
        {
            return false;
        }
        if let Some(ref model_pat) = self.model
            && !info.model.as_deref().is_some_and(|m| model_pat.matches(m))
        {
            return false;
        }
        if let Some(ref prompt_pat) = self.prompt
            && !info
                .prompt
                .as_deref()
                .is_some_and(|p| prompt_pat.matches(p))
        {
            return false;
        }
        if let Some(ref sys_pat) = self.system
            && !info.system.as_deref().is_some_and(|s| sys_pat.matches(s))
        {
            return false;
        }
        if let Some(expected_has) = self.has_tool_result
            && info.has_tool_result != expected_has
        {
            return false;
        }
        if let Some(ref tr_pat) = self.tool_result {
            let matched = info.tool_results.iter().any(|tr| {
                tr.name.as_deref().is_some_and(|n| tr_pat.matches(n))
                    || tr.call_id.as_deref().is_some_and(|id| tr_pat.matches(id))
            });
            if !matched {
                return false;
            }
        }
        if let Some(expected_stream) = self.stream
            && info.stream != expected_stream
        {
            return false;
        }
        true
    }

    /// Human-readable expected description for diagnostics.
    #[must_use]
    pub fn describe(&self) -> String {
        let mut parts = Vec::new();
        if let Some(proto) = self.protocol {
            parts.push(format!("protocol {proto:?}").to_lowercase());
        }
        if let Some(ref m) = self.model {
            parts.push(format!("model {}", m.describe()));
        }
        if let Some(ref p) = self.prompt {
            parts.push(format!("prompt {}", p.describe()));
        }
        if let Some(ref s) = self.system {
            parts.push(format!("system {}", s.describe()));
        }
        if let Some(ref tr) = self.tool_result {
            parts.push(format!("tool_result {}", tr.describe()));
        }
        if let Some(has_tr) = self.has_tool_result {
            parts.push(format!("has_tool_result={has_tr}"));
        }
        if let Some(st) = self.stream {
            parts.push(format!("stream={st}"));
        }
        if parts.is_empty() {
            "any AI request".to_string()
        } else {
            parts.join(" + ")
        }
    }

    /// Human-readable summary of actual incoming AI request for diagnostics.
    #[must_use]
    pub fn describe_actual(
        path: &str,
        query: Option<&str>,
        parsed_json: Option<&Value>,
    ) -> String {
        let info = AiRequestInfo::extract(path, query, parsed_json);
        let mut parts = Vec::new();
        if let Some(proto) = info.inferred_protocol {
            parts.push(format!("protocol={proto:?}").to_lowercase());
        }
        if let Some(ref model) = info.model {
            parts.push(format!("model=\"{model}\""));
        }
        if let Some(ref prompt) = info.prompt {
            let short: String = prompt.chars().take(48).collect();
            parts.push(format!("prompt=\"{short}\""));
        }
        if info.has_tool_result {
            let names: Vec<&str> = info
                .tool_results
                .iter()
                .filter_map(|tr| tr.name.as_deref())
                .collect();
            if names.is_empty() {
                parts.push(format!("tool_results={}", info.tool_results.len()));
            } else {
                parts.push(format!("tool_results=[{}]", names.join(", ")));
            }
        } else {
            parts.push("has_tool_result=false".to_string());
        }
        parts.push(format!("stream={}", info.stream));
        parts.join(", ")
    }
}
