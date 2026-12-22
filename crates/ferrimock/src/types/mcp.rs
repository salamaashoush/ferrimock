//! First-class MCP (Model Context Protocol) JSON-RPC request matcher.
//!
//! Compiles under the base `engine` feature (peer of [`crate::types::GraphQLMatcher`])
//! so routing, diagnostics, and validation always understand `match.mcp`.

use globset::{Glob, GlobMatcher};
use regex::Regex;
use rustc_hash::FxHashMap;
use serde_json::Value;

use crate::types::json_path_lookup;

/// Pattern used for MCP method, tool, resource URI, and prompt matching.
#[derive(Debug, Clone)]
pub enum McpPattern {
    /// Exact literal match.
    Exact(String),
    /// Glob wildcard match (`*`, `?`).
    Glob(GlobMatcher),
    /// Regular expression match (parsed from `~<regex>`).
    Regex(Regex),
    /// RFC 6570 simple URI template (`logs://service/{name}`, `repo://{owner}/{+path}`).
    /// Captures named placeholders into `MockMatch.captures`.
    UriTemplate { template: String, regex: Regex },
}

impl McpPattern {
    /// Parse a raw pattern string into an [`McpPattern`].
    ///
    /// Rules:
    /// - `~<regex>` -> [`McpPattern::Regex`]
    /// - When `allow_uri_template` is true and string contains `{...}` -> [`McpPattern::UriTemplate`]
    /// - Contains `*` or `?` -> [`McpPattern::Glob`]
    /// - Otherwise -> [`McpPattern::Exact`]
    pub fn parse(raw: &str, allow_uri_template: bool) -> crate::Result<Self> {
        if let Some(re_str) = raw.strip_prefix('~') {
            let re = Regex::new(re_str)
                .map_err(|e| crate::mp_err!("Invalid MCP regex pattern '{raw}': {e}"))?;
            return Ok(Self::Regex(re));
        }
        if allow_uri_template && raw.contains('{') && raw.contains('}') {
            let regex = compile_uri_template_regex(raw)?;
            return Ok(Self::UriTemplate {
                template: raw.to_string(),
                regex,
            });
        }
        if raw.contains('*') || raw.contains('?') {
            let glob = Glob::new(raw)
                .map_err(|e| crate::mp_err!("Invalid MCP glob pattern '{raw}': {e}"))?;
            return Ok(Self::Glob(glob.compile_matcher()));
        }
        Ok(Self::Exact(raw.to_string()))
    }

    /// Check whether `value` matches this pattern.
    #[must_use]
    pub fn matches(&self, value: &str) -> bool {
        match self {
            Self::Exact(expected) => value == expected,
            Self::Glob(glob) => glob.is_match(value),
            Self::Regex(re) | Self::UriTemplate { regex: re, .. } => re.is_match(value),
        }
    }

    /// Extract named captures from a URI template or regex match.
    #[must_use]
    pub fn extract_captures(&self, value: &str) -> Option<FxHashMap<String, String>> {
        let re = match self {
            Self::UriTemplate { regex, .. } | Self::Regex(regex) => regex,
            Self::Exact(_) | Self::Glob(_) => return None,
        };
        if re.captures_len() <= 1 {
            return None;
        }
        let caps = re.captures(value)?;
        let mut out = FxHashMap::default();
        for name in re.capture_names().flatten() {
            if let Some(m) = caps.name(name) {
                out.insert(name.to_string(), m.as_str().to_string());
            }
        }
        (!out.is_empty()).then_some(out)
    }

    /// Exact literal string if this is [`McpPattern::Exact`].
    #[must_use]
    pub fn as_exact(&self) -> Option<&str> {
        match self {
            Self::Exact(s) => Some(s.as_str()),
            _ => None,
        }
    }

    /// URI template string if this is [`McpPattern::UriTemplate`].
    #[must_use]
    pub fn as_uri_template(&self) -> Option<&str> {
        match self {
            Self::UriTemplate { template, .. } => Some(template.as_str()),
            _ => None,
        }
    }

    /// Human-readable representation for diagnostics and error reports.
    #[must_use]
    pub fn describe(&self) -> String {
        match self {
            Self::Exact(s) => format!("\"{s}\""),
            Self::Glob(g) => format!("glob \"{}\"", g.glob().glob()),
            Self::Regex(re) => format!("regex \"{}\"", re.as_str()),
            Self::UriTemplate { template, .. } => format!("template \"{template}\""),
        }
    }
}

/// Compile an RFC 6570 simple/reserved URI template (`logs://service/{name}`,
/// `file:///{+path}`) into an anchored regex with named capture groups.
pub fn compile_uri_template_regex(template: &str) -> crate::Result<Regex> {
    use std::fmt::Write as _;

    let mut regex_str = String::from("^");
    let mut rest = template;
    while let Some((before, after_open)) = rest.split_once('{') {
        regex_str.push_str(&regex::escape(before));
        let Some((expr, after_close)) = after_open.split_once('}') else {
            return Err(crate::mp_err!(
                "Invalid MCP URI template '{template}': unclosed '{{'"
            ));
        };
        let (reserved, raw_name) = if let Some(n) = expr.strip_prefix('+') {
            (true, n.trim())
        } else {
            (false, expr.trim())
        };
        if raw_name.is_empty()
            || !raw_name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_')
        {
            return Err(crate::mp_err!(
                "Invalid MCP URI template parameter '{{{expr}}}' in '{template}'"
            ));
        }
        if reserved {
            let _ = write!(regex_str, "(?P<{raw_name}>.+)");
        } else {
            let _ = write!(regex_str, "(?P<{raw_name}>[^/]+)");
        }
        rest = after_close;
    }
    regex_str.push_str(&regex::escape(rest));
    regex_str.push('$');

    Regex::new(&regex_str).map_err(|e| crate::mp_err!("Invalid MCP URI template '{template}': {e}"))
}

/// First-class MCP JSON-RPC request matcher.
#[derive(Debug, Clone, Default)]
pub struct McpMatcher {
    /// Wildcard matcher (`match.mcp: "*"` or lifecycle handler): matches any MCP request.
    pub match_any: bool,
    /// JSON-RPC `method` matcher (e.g. `tools/call`, `resources/read`, `prompts/get`).
    pub method: Option<McpPattern>,
    /// Tool name matcher (implies `method == "tools/call"` unless `method` overrides it).
    pub tool: Option<McpPattern>,
    /// Resource URI matcher (implies `method == "resources/read"` unless `method` overrides it).
    pub resource: Option<McpPattern>,
    /// Prompt name matcher (implies `method == "prompts/get"` unless `method` overrides it).
    pub prompt: Option<McpPattern>,
    /// Argument constraints inside `params.arguments` (supports dot paths via [`json_path_lookup`]).
    pub arguments: FxHashMap<String, Value>,
    /// Parameter constraints inside `params` (supports dot paths via [`json_path_lookup`]).
    pub params: FxHashMap<String, Value>,
}

/// Begins the `requestState` of a call that its endpoint continues.
pub(crate) const MCP_WAITING_CALL_PREFIX: &str = "ferrimock-call-";

impl McpMatcher {
    /// Wildcard matcher matching any MCP endpoint request (used by `serve: mcp` lifecycle).
    #[must_use]
    pub fn any() -> Self {
        Self {
            match_any: true,
            ..Self::default()
        }
    }

    /// Exact tool-call matcher (`method == "tools/call"` and `params.name == name`).
    pub fn tool_exact(name: impl Into<String>) -> Self {
        Self {
            tool: Some(McpPattern::Exact(name.into())),
            ..Self::default()
        }
    }

    /// Resource URI matcher (`method == "resources/read"` and `params.uri` matching pattern).
    pub fn resource_pattern(pattern: McpPattern) -> Self {
        Self {
            resource: Some(pattern),
            ..Self::default()
        }
    }

    /// Exact prompt matcher (`method == "prompts/get"` and `params.name == name`).
    pub fn prompt_exact(name: impl Into<String>) -> Self {
        Self {
            prompt: Some(McpPattern::Exact(name.into())),
            ..Self::default()
        }
    }

    /// Match a request (method + optional parsed JSON body).
    ///
    /// For `match_any: true`, matches any request on the MCP endpoint (including
    /// Streamable HTTP `GET` SSE streams, `DELETE` session teardowns, and malformed
    /// JSON-RPC POSTs so the MCP lifecycle handler can return proper JSON-RPC errors).
    #[must_use]
    pub fn matches(&self, http_method: &http::Method, parsed_json: Option<&Value>) -> bool {
        self.matches_with_captures(http_method, parsed_json)
            .is_some()
    }

    /// Match and return any URI-template / regex captures extracted from the MCP payload.
    #[must_use]
    pub fn matches_with_captures(
        &self,
        http_method: &http::Method,
        parsed_json: Option<&Value>,
    ) -> Option<FxHashMap<String, String>> {
        if self.match_any {
            return Some(FxHashMap::default());
        }

        // Specific MCP capability matchers operate on POST JSON-RPC envelopes.
        if *http_method != http::Method::POST {
            return None;
        }
        let obj = parsed_json?.as_object()?;
        let rpc_method = obj.get("method").and_then(Value::as_str)?;
        let params = obj.get("params");

        // A client coming back with an answer continues a call that was matched
        // before. Matching it again would count it, and spend a `times:`, twice.
        let continues = params
            .and_then(|p| p.get("requestState"))
            .and_then(Value::as_str)
            .is_some_and(|state| state.starts_with(MCP_WAITING_CALL_PREFIX));
        if continues {
            return None;
        }

        // 1. Explicit or implied JSON-RPC method check
        if let Some(ref method_pat) = self.method {
            if !method_pat.matches(rpc_method) {
                return None;
            }
        } else if self.tool.is_some() {
            if rpc_method != "tools/call" {
                return None;
            }
        } else if self.resource.is_some() {
            if rpc_method != "resources/read" {
                return None;
            }
        } else if self.prompt.is_some() && rpc_method != "prompts/get" {
            return None;
        }

        let mut captures = FxHashMap::default();

        // 2. Tool name match (`params.name`)
        if let Some(ref tool_pat) = self.tool {
            let name = params.and_then(|p| p.get("name")).and_then(Value::as_str)?;
            if !tool_pat.matches(name) {
                return None;
            }
            if let Some(caps) = tool_pat.extract_captures(name) {
                captures.extend(caps);
            }
        }

        // 3. Resource URI match (`params.uri`) + URI template capture extraction
        if let Some(ref res_pat) = self.resource {
            let uri = params.and_then(|p| p.get("uri")).and_then(Value::as_str)?;
            if !res_pat.matches(uri) {
                return None;
            }
            if let Some(caps) = res_pat.extract_captures(uri) {
                captures.extend(caps);
            }
        }

        // 4. Prompt name match (`params.name`)
        if let Some(ref prompt_pat) = self.prompt {
            let name = params.and_then(|p| p.get("name")).and_then(Value::as_str)?;
            if !prompt_pat.matches(name) {
                return None;
            }
            if let Some(caps) = prompt_pat.extract_captures(name) {
                captures.extend(caps);
            }
        }

        // 5. `params.arguments` constraints
        if !self.arguments.is_empty() {
            let args = params.and_then(|p| p.get("arguments"))?;
            for (path, expected) in &self.arguments {
                let actual = json_path_lookup(args, path)?;
                if !value_matches(actual, expected) {
                    return None;
                }
            }
        }

        // 6. Arbitrary `params` constraints
        if !self.params.is_empty() {
            let p = params?;
            for (path, expected) in &self.params {
                let actual = json_path_lookup(p, path)?;
                if !value_matches(actual, expected) {
                    return None;
                }
            }
        }

        Some(captures)
    }

    /// Human-readable description of expected MCP match criteria for diagnostics.
    #[must_use]
    pub fn describe(&self) -> String {
        if self.match_any {
            return "any MCP request".to_string();
        }
        let mut parts = Vec::new();
        if let Some(ref m) = self.method {
            parts.push(format!("method {}", m.describe()));
        }
        if let Some(ref t) = self.tool {
            parts.push(format!("tool {}", t.describe()));
        }
        if let Some(ref r) = self.resource {
            parts.push(format!("resource {}", r.describe()));
        }
        if let Some(ref p) = self.prompt {
            parts.push(format!("prompt {}", p.describe()));
        }
        if !self.arguments.is_empty() {
            let mut entries: Vec<String> = self
                .arguments
                .iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect();
            entries.sort_unstable();
            parts.push(format!("arguments {{{}}}", entries.join(", ")));
        }
        if !self.params.is_empty() {
            let mut entries: Vec<String> = self
                .params
                .iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect();
            entries.sort_unstable();
            parts.push(format!("params {{{}}}", entries.join(", ")));
        }
        if parts.is_empty() {
            "any MCP request".to_string()
        } else {
            parts.join(" + ")
        }
    }

    /// Summarize the actual incoming MCP request for near-miss diagnostics.
    #[must_use]
    pub fn describe_actual(http_method: &http::Method, parsed_json: Option<&Value>) -> String {
        if *http_method != http::Method::POST {
            return format!("{http_method} (not JSON-RPC POST)");
        }
        let Some(obj) = parsed_json.and_then(Value::as_object) else {
            return "(no JSON-RPC object)".to_string();
        };
        let Some(method) = obj.get("method").and_then(Value::as_str) else {
            return "(missing JSON-RPC method)".to_string();
        };
        let params = obj.get("params");
        match method {
            "tools/call" => {
                let name = params
                    .and_then(|p| p.get("name"))
                    .and_then(Value::as_str)
                    .unwrap_or("<unnamed>");
                if let Some(args) = params.and_then(|p| p.get("arguments")) {
                    format!("tools/call \"{name}\" arguments={args}")
                } else {
                    format!("tools/call \"{name}\"")
                }
            }
            "resources/read" => {
                let uri = params
                    .and_then(|p| p.get("uri"))
                    .and_then(Value::as_str)
                    .unwrap_or("<none>");
                format!("resources/read \"{uri}\"")
            }
            "prompts/get" => {
                let name = params
                    .and_then(|p| p.get("name"))
                    .and_then(Value::as_str)
                    .unwrap_or("<unnamed>");
                format!("prompts/get \"{name}\"")
            }
            other => format!("method \"{other}\""),
        }
    }
}

fn value_matches(actual: &Value, expected: &Value) -> bool {
    if actual == expected {
        return true;
    }
    if let (Some(actual_str), Some(expected_str)) = (actual.as_str(), expected.as_str())
        && let Some(re_str) = expected_str.strip_prefix('~')
        && let Ok(re) = Regex::new(re_str)
    {
        return re.is_match(actual_str);
    }
    false
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn matches_tool_and_nested_arguments() {
        let mut arguments = FxHashMap::default();
        arguments.insert("target".to_string(), json!("prod"));
        arguments.insert("opts.force".to_string(), json!(true));
        let matcher = McpMatcher {
            tool: Some(McpPattern::Exact("deploy_service".to_string())),
            arguments,
            ..McpMatcher::default()
        };

        let hit = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "deploy_service",
                "arguments": { "target": "prod", "opts": { "force": true } }
            }
        });
        assert!(matcher.matches(&http::Method::POST, Some(&hit)));

        let miss = json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "deploy_service",
                "arguments": { "target": "staging", "opts": { "force": true } }
            }
        });
        assert!(!matcher.matches(&http::Method::POST, Some(&miss)));
    }

    #[test]
    fn resource_uri_template_extracts_captures() {
        let pat = McpPattern::parse("logs://service/{name}/{+path}", true).unwrap();
        let matcher = McpMatcher::resource_pattern(pat);
        let req = json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "resources/read",
            "params": { "uri": "logs://service/payments/2026/app.log" }
        });
        let caps = matcher
            .matches_with_captures(&http::Method::POST, Some(&req))
            .expect("should match URI template");
        assert_eq!(caps.get("name").map(String::as_str), Some("payments"));
        assert_eq!(caps.get("path").map(String::as_str), Some("2026/app.log"));
    }
}
