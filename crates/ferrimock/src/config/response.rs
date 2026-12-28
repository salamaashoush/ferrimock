//! Response configuration

use super::ai::AiResponseConfig;
use super::duration::DurationSpec;
use super::mcp::McpResponseConfig;
use super::patches::{HeaderPatchesConfig, JsonPatchConfig, RegexReplaceConfig};
use super::streaming::{SseConfig, WsConfig};
use crate::types::{BodySource, PatchOperation, ResponseGenerator};
use http::StatusCode;
use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};

/// Patches applied to upstream response (passthrough mode only)
///
/// Used under `response.patches` in mock config files.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ResponsePatchesConfig {
    /// RFC 6902 JSON Patch operations
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub operations: Vec<JsonPatchConfig>,

    /// JSONPath-style patches (simpler syntax)
    #[serde(default, skip_serializing_if = "FxHashMap::is_empty")]
    #[allow(clippy::disallowed_types)]
    #[cfg_attr(
        feature = "schema",
        schemars(with = "std::collections::HashMap<String, serde_json::Value>")
    )]
    pub jsonpath: FxHashMap<String, serde_json::Value>,

    /// Regex replacements
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub regex: Vec<RegexReplaceConfig>,

    /// Header operations
    #[serde(default, skip_serializing_if = "HeaderPatchesConfig::is_empty")]
    pub headers: HeaderPatchesConfig,
}

/// What a mock answers: a status, headers, and one body.
///
/// ```yaml
/// response: { status: 201, json: { id: 7 } }
/// response: { file: invoice.pdf }
/// response: { sse: { events: [one, two] } }
/// ```
#[derive(Debug, Clone, Default)]
pub struct ResponseConfig {
    pub status: Option<u16>,
    pub headers: FxHashMap<String, String>,
    pub body: Body,
}

/// The one thing that is in an answer.
#[derive(Debug, Clone, Default)]
pub enum Body {
    /// Nothing is said of it.
    #[default]
    Unsaid,
    /// `text`: as it is written.
    Text(String),
    /// `json`: any value, sent as `application/json`.
    Json(serde_json::Value),
    /// `template`: rendered for each request.
    Template(String),
    /// `template: { file }`
    TemplateFile(String),
    /// `file`: a file, a folder, or a `data:` URL.
    File(String),
    /// `stream`: pieces, with time between them.
    Stream(Vec<PieceConfig>),
    /// `sse`: Server-Sent Events.
    Sse(Box<SseConfig>),
    /// `ws`: what a WebSocket does.
    Ws(Box<WsConfig>),
    /// `ai`: the answer of a language model.
    Ai(Box<AiResponseConfig>),
    /// `mcp`: the answer of a tool, resource or prompt.
    Mcp(Box<McpResponseConfig>),
    /// `error`: no answer at all.
    Error(ErrorConfig),
}

/// How a request fails without an answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ErrorConfig {
    /// The connection closes before a status line: `fetch` throws a `TypeError`.
    Network,
}

/// A piece of a `stream`: one of `text`, `json`, `template` and `base64`, or
/// only the time to wait.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PieceConfig {
    /// How long to wait before it, such as `200ms`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delay: Option<DurationSpec>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// A value on a line of its own, as NDJSON has it.
    #[serde(
        default,
        deserialize_with = "present",
        skip_serializing_if = "Option::is_none"
    )]
    #[cfg_attr(feature = "schema", schemars(with = "Option<serde_json::Value>"))]
    pub json: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub template: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base64: Option<String>,
}

/// `null` is a value where a field is there at all.
fn present<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<serde_json::Value>, D::Error> {
    serde_json::Value::deserialize(deserializer).map(Some)
}

/// `template: "Hi {{ name }}"`, or `template: { file: greeting.txt }`.
#[derive(Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(untagged)]
enum TemplateText {
    Inline(String),
    InFile { file: String },
}

/// The answer as a file has it.
#[derive(Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[cfg_attr(feature = "schema", schemars(rename = "ResponseConfig"))]
#[serde(default)]
struct Written {
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<u16>,
    #[serde(skip_serializing_if = "FxHashMap::is_empty")]
    #[allow(clippy::disallowed_types)]
    #[cfg_attr(
        feature = "schema",
        schemars(with = "std::collections::HashMap<String, String>")
    )]
    headers: FxHashMap<String, String>,
    /// Text, as it is written.
    #[serde(skip_serializing_if = "Option::is_none")]
    text: Option<String>,
    /// Any value, sent as `application/json`.
    #[serde(deserialize_with = "present", skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(with = "Option<serde_json::Value>"))]
    json: Option<serde_json::Value>,
    /// A Tera template, or `{ file }` with one.
    #[serde(skip_serializing_if = "Option::is_none")]
    template: Option<TemplateText>,
    /// A file, a folder of which the rest of the URL names a file, or a `data:`
    /// URL.
    #[serde(skip_serializing_if = "Option::is_none")]
    file: Option<String>,
    /// Pieces that are sent one after another.
    #[serde(skip_serializing_if = "Option::is_none")]
    stream: Option<Vec<PieceConfig>>,
    /// Server-Sent Events.
    #[serde(skip_serializing_if = "Option::is_none")]
    sse: Option<Box<SseConfig>>,
    /// What a WebSocket does.
    #[serde(skip_serializing_if = "Option::is_none")]
    ws: Option<Box<WsConfig>>,
    /// The answer of a language model.
    #[serde(skip_serializing_if = "Option::is_none")]
    ai: Option<Box<AiResponseConfig>>,
    /// The answer of an MCP tool, resource or prompt.
    #[serde(skip_serializing_if = "Option::is_none")]
    mcp: Option<Box<McpResponseConfig>>,
    /// Fail without an answer.
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<ErrorConfig>,
}

impl<'de> Deserialize<'de> for ResponseConfig {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let written = Written::deserialize(deserializer)?;
        let mut bodies: Vec<(&str, Body)> = Vec::new();
        let mut add = |name, body: Option<Body>| bodies.extend(body.map(|body| (name, body)));
        add("text", written.text.map(Body::Text));
        add("json", written.json.map(Body::Json));
        add(
            "template",
            written.template.map(|template| match template {
                TemplateText::Inline(text) => Body::Template(text),
                TemplateText::InFile { file } => Body::TemplateFile(file),
            }),
        );
        add("file", written.file.map(Body::File));
        add("stream", written.stream.map(Body::Stream));
        add("sse", written.sse.map(Body::Sse));
        add("ws", written.ws.map(Body::Ws));
        add("ai", written.ai.map(Body::Ai));
        add("mcp", written.mcp.map(Body::Mcp));
        add("error", written.error.map(Body::Error));
        if bodies.len() > 1 {
            let names: Vec<&str> = bodies.iter().map(|(name, _)| *name).collect();
            return Err(serde::de::Error::custom(format!(
                "a response has one body, and this one has {}",
                names.join(" and ")
            )));
        }
        Ok(Self {
            status: written.status,
            headers: written.headers,
            body: bodies.pop().map_or_default(|(_, body)| body),
        })
    }
}

impl Serialize for ResponseConfig {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut written = Written {
            status: self.status,
            headers: self.headers.clone(),
            ..Written::default()
        };
        match self.body.clone() {
            Body::Unsaid => {}
            Body::Text(text) => written.text = Some(text),
            Body::Json(value) => written.json = Some(value),
            Body::Template(text) => written.template = Some(TemplateText::Inline(text)),
            Body::TemplateFile(file) => written.template = Some(TemplateText::InFile { file }),
            Body::File(file) => written.file = Some(file),
            Body::Stream(pieces) => written.stream = Some(pieces),
            Body::Sse(sse) => written.sse = Some(sse),
            Body::Ws(ws) => written.ws = Some(ws),
            Body::Ai(ai) => written.ai = Some(ai),
            Body::Mcp(mcp) => written.mcp = Some(mcp),
            Body::Error(error) => written.error = Some(error),
        }
        written.serialize(serializer)
    }
}

#[cfg(feature = "schema")]
impl schemars::JsonSchema for ResponseConfig {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "ResponseConfig".into()
    }

    fn json_schema(generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
        Written::json_schema(generator)
    }
}

impl ResponseConfig {
    /// One with this body, and `200`.
    #[must_use]
    pub fn of(body: Body) -> Self {
        Self {
            body,
            ..Self::default()
        }
    }

    /// `json` as the text that is sent for it, with its `content-type`.
    pub fn json_to_text(&mut self) {
        if let Body::Json(value) = &self.body {
            self.body = Body::Text(value.to_string());
            let is_kind = |name: &String| name.eq_ignore_ascii_case("content-type");
            if !self.headers.keys().any(is_kind) {
                let kind = ("content-type".to_string(), "application/json".to_string());
                self.headers.extend([kind]);
            }
        }
    }

    /// Text that is JSON as `json`, where that sends the same, byte for byte.
    #[cfg(feature = "har")]
    pub(crate) fn text_to_json(&mut self) {
        let Body::Text(text) = &self.body else {
            return;
        };
        let is_kind = |name: &str| name.eq_ignore_ascii_case("content-type");
        let mut kinds = self.headers.iter().filter(|(name, _)| is_kind(name));
        if kinds
            .next()
            .is_none_or(|(_, kind)| kind != "application/json")
        {
            return;
        }
        let Ok(value) = serde_json::from_str::<serde_json::Value>(text) else {
            return;
        };
        let written = value.to_string();
        if (value.is_object() || value.is_array()) && written == *text {
            self.headers.retain(|name, _| !is_kind(name));
            self.body = Body::Json(value);
        }
    }

    pub fn text(&self) -> Option<&String> {
        match &self.body {
            Body::Text(text) => Some(text),
            _ => None,
        }
    }

    pub fn json(&self) -> Option<&serde_json::Value> {
        match &self.body {
            Body::Json(value) => Some(value),
            _ => None,
        }
    }

    pub fn template(&self) -> Option<&String> {
        match &self.body {
            Body::Template(text) => Some(text),
            _ => None,
        }
    }

    pub fn template_file(&self) -> Option<&String> {
        match &self.body {
            Body::TemplateFile(file) => Some(file),
            _ => None,
        }
    }

    pub fn file(&self) -> Option<&String> {
        match &self.body {
            Body::File(file) => Some(file),
            _ => None,
        }
    }

    pub fn mcp(&self) -> Option<&McpResponseConfig> {
        match &self.body {
            Body::Mcp(mcp) => Some(mcp),
            _ => None,
        }
    }

    pub fn ai(&self) -> Option<&AiResponseConfig> {
        match &self.body {
            Body::Ai(ai) => Some(ai),
            _ => None,
        }
    }

    pub fn sse(&self) -> Option<&SseConfig> {
        match &self.body {
            Body::Sse(sse) => Some(sse),
            _ => None,
        }
    }

    pub fn ws(&self) -> Option<&WsConfig> {
        match &self.body {
            Body::Ws(ws) => Some(ws),
            _ => None,
        }
    }

    pub fn status(&self) -> Option<u16> {
        self.status
    }

    /// The text of a body that is written out, whatever kind it is of.
    #[must_use]
    pub fn written(&self) -> Option<std::borrow::Cow<'_, str>> {
        match &self.body {
            Body::Text(text) | Body::Template(text) => Some(text.into()),
            Body::Json(value) => Some(value.to_string().into()),
            _ => None,
        }
    }

    /// Whether it answers by itself. Only a status and headers do not, which
    /// go on top of what `patch` or `serve` have.
    #[must_use]
    pub const fn has_body(&self) -> bool {
        !matches!(self.body, Body::Unsaid)
    }

    /// Convert to ResolvedResponse
    pub fn into_resolved_response(self) -> ResolvedResponse {
        let mut headers = self.headers;
        let body = match self.body {
            Body::Text(inline) => BodyConfig::Inline { inline },
            Body::Json(value) => {
                let is_typed = headers
                    .keys()
                    .any(|name| name.eq_ignore_ascii_case("content-type"));
                if !is_typed {
                    headers.insert("Content-Type".to_string(), "application/json".to_string());
                }
                BodyConfig::Inline {
                    inline: value.to_string(),
                }
            }
            Body::Template(template) => BodyConfig::Template { template },
            Body::TemplateFile(template_file) => BodyConfig::TemplateFile { template_file },
            Body::File(file) => BodyConfig::File { file },
            // Desugars to the marker the server and the interceptor already
            // honour. It tears the connection down, so no status reaches the wire.
            Body::Error(ErrorConfig::Network) => BodyConfig::Template {
                template: format!(
                    r#"{{"headers": {{"{}": "1"}}, "body": ""}}"#,
                    crate::types::NETWORK_ERROR_HEADER
                ),
            },
            Body::Unsaid
            | Body::Stream(_)
            | Body::Sse(_)
            | Body::Ws(_)
            | Body::Ai(_)
            | Body::Mcp(_) => BodyConfig::Empty,
        };
        ResolvedResponse {
            status: self.status.unwrap_or(200),
            headers,
            body,
        }
    }
}

/// Body configuration
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(untagged)]
pub enum BodyConfig {
    /// Inline body content
    Inline { inline: String },

    /// Body from file
    File { file: String },

    /// Template body content
    Template { template: String },

    /// Template from file
    TemplateFile { template_file: String },

    /// Empty body (default)
    #[default]
    Empty,
}

impl BodyConfig {
    /// Returns true if this is an empty body
    pub fn is_empty(&self) -> bool {
        matches!(self, BodyConfig::Empty)
    }
}

/// Resolved response configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ResolvedResponse {
    /// HTTP status code
    #[serde(default = "default_status")]
    pub status: u16,

    /// Response headers
    #[serde(default, skip_serializing_if = "FxHashMap::is_empty")]
    #[allow(clippy::disallowed_types)]
    #[cfg_attr(
        feature = "schema",
        schemars(with = "std::collections::HashMap<String, String>")
    )]
    pub headers: FxHashMap<String, String>,

    /// Response body configuration
    #[serde(default, skip_serializing_if = "BodyConfig::is_empty")]
    pub body: BodyConfig,
}

impl ResolvedResponse {
    /// Convert to response generator with config directory for resolving relative file paths
    pub async fn into_response_generator_with_dir(
        self,
        config_dir: Option<&std::path::Path>,
    ) -> crate::Result<ResponseGenerator> {
        self.into_response_generator_with_caching(true, config_dir)
            .await
    }

    /// Internal implementation that can optionally pre-cache files
    async fn into_response_generator_with_caching(
        self,
        cache_files: bool,
        config_dir: Option<&std::path::Path>,
    ) -> crate::Result<ResponseGenerator> {
        let status = StatusCode::from_u16(self.status)
            .map_err(|e| crate::mp_err!("Invalid status code {}: {}", self.status, e))?;

        let body = match self.body {
            BodyConfig::Inline { inline } => {
                // Zero-copy inline content via Bytes (internally ref-counted)
                BodySource::Inline(bytes::Bytes::from(inline))
            }
            // The file itself, for what is no text and has no file of its own.
            BodyConfig::File { file } if file.starts_with("data:") => {
                let (_, content) = file
                    .split_once(";base64,")
                    .ok_or_else(|| crate::mp_err!("a `data:` file has to be base64"))?;
                BodySource::Inline(decoded_body(content)?.into())
            }
            BodyConfig::File { file } => {
                // Resolve file path relative to config directory if provided
                let path = if let Some(dir) = config_dir {
                    dir.join(&file)
                } else {
                    std::path::PathBuf::from(&file)
                };

                // One that is not built yet is a folder if it is written as one.
                if file.ends_with('/') {
                    BodySource::Folder(crate::files::Folder::new(path))
                } else {
                    Box::pin(stored(path, cache_files)).await
                }
            }
            BodyConfig::Template { template } => BodySource::template(template),
            BodyConfig::TemplateFile { template_file } => {
                let path = if let Some(dir) = config_dir {
                    dir.join(&template_file)
                } else {
                    std::path::PathBuf::from(&template_file)
                };

                let template = crate::fs::read_to_string(&path).await.map_err(|e| {
                    crate::mp_err!("Failed to read template file {}: {e}", path.display())
                })?;

                BodySource::template(template)
            }
            BodyConfig::Empty => BodySource::inline(""),
        };

        let mut response = ResponseGenerator::new(status, body);
        response.headers = self.headers;

        Ok(response)
    }
}

/// A file or a folder, as it is best kept for answering.
async fn stored(path: std::path::PathBuf, may_keep: bool) -> BodySource {
    if crate::fs::is_folder(&path).await {
        return BodySource::Folder(crate::files::Folder::new(path));
    }
    let known = crate::fs::stat(&path).await.ok().flatten();
    if !may_keep
        || known
            .as_ref()
            .is_some_and(|known| known.size > crate::files::LARGE)
    {
        return BodySource::File(path);
    }
    match crate::fs::read(&path).await {
        Ok(content) => {
            let modified = known.map(|known| known.modified);
            let file = crate::files::StoredFile::new(&path, content.into(), modified);
            BodySource::FileCached(std::sync::Arc::new(file))
        }
        // It is asked for again with each request, so that it can be made while
        // the mocks are up.
        Err(e) => {
            tracing::warn!(
                file = %path.display(),
                error = %e,
                "failed to pre-load response body; falling back to loading it on demand"
            );
            BodySource::File(path)
        }
    }
}

/// Convert ResponsePatchesConfig to PatchOperations
pub fn parse_patches_config(config: ResponsePatchesConfig) -> crate::Result<Vec<PatchOperation>> {
    let mut operations = Vec::new();

    // Parse JSON Patch operations (RFC 6902)
    if !config.operations.is_empty() {
        let json_patch_str = serde_json::to_string(&config.operations)
            .map_err(|e| crate::mp_err!("Failed to serialize JSON Patch operations: {e}"))?;
        let json_patch: json_patch::Patch = serde_json::from_str(&json_patch_str)
            .map_err(|e| crate::mp_err!("Failed to parse JSON Patch operations: {e}"))?;
        operations.push(PatchOperation::JsonPatch(json_patch));
    }

    // Parse JSONPath patches
    for (path, value) in config.jsonpath {
        operations.push(PatchOperation::JsonPath { path, value });
    }

    // Parse regex replacements
    for regex_config in config.regex {
        let pattern = regex::Regex::new(&regex_config.pattern).map_err(|e| {
            crate::mp_err!("Invalid regex pattern '{}': {}", regex_config.pattern, e)
        })?;
        operations.push(PatchOperation::RegexReplace {
            pattern,
            replacement: regex_config.replacement,
        });
    }

    // Parse header additions
    for (name, value) in config.headers.add {
        operations.push(PatchOperation::HeaderAdd { name, value });
    }

    // Parse header removals
    for name in config.headers.remove {
        operations.push(PatchOperation::HeaderRemove { name });
    }

    Ok(operations)
}

fn default_status() -> u16 {
    200
}

/// The bytes of a base64 body.
pub(crate) fn decoded_body(text: &str) -> crate::Result<Vec<u8>> {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD
        .decode(text.trim())
        .map_err(|error| crate::mp_err!("a body is no base64: {error}"))
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::needless_collect
)]
mod tests {
    use super::*;

    #[test]
    fn test_resolved_response_default_status() {
        let yaml = r#"
body:
  inline: "{}"
"#;

        let config: ResolvedResponse =
            crate::yaml::from_str(yaml).expect("Failed to parse YAML config");
        assert_eq!(config.status, 200);
    }

    #[tokio::test]
    async fn test_response_headers() {
        let yaml = r#"
status: 200
body:
  inline: "{}"
headers:
  content-type: "application/json"
  x-custom: "value"
"#;

        let config: ResolvedResponse =
            crate::yaml::from_str(yaml).expect("Failed to parse YAML config");
        let generator = config
            .into_response_generator_with_dir(None)
            .await
            .expect("Failed to convert to response generator");

        assert_eq!(generator.headers.len(), 2);
        assert_eq!(
            generator
                .headers
                .get("content-type")
                .expect("content-type header should exist"),
            "application/json"
        );
        assert_eq!(
            generator
                .headers
                .get("x-custom")
                .expect("x-custom header should exist"),
            "value"
        );
    }

    #[tokio::test]
    async fn test_valid_status_codes() {
        let yaml = r#"
status: 200
body:
  inline: "{}"
"#;

        let config: ResolvedResponse =
            crate::yaml::from_str(yaml).expect("Failed to parse YAML config");
        let result = config.into_response_generator_with_dir(None).await;

        assert!(result.is_ok());
        assert_eq!(result.expect("Result should be Ok").status.as_u16(), 200);
    }

    #[test]
    fn test_return_json_auto_content_type() {
        // When using response.json, Content-Type should be auto-added
        let yaml = r#"
status: 200
json:
  message: "hello"
  count: 42
"#;

        let config: ResponseConfig =
            crate::yaml::from_str(yaml).expect("Failed to parse YAML config");
        let resolved_response = config.into_resolved_response();

        assert_eq!(
            resolved_response.headers.get("Content-Type"),
            Some(&"application/json".to_string()),
            "Content-Type should be auto-added for response.json"
        );
    }

    #[test]
    fn test_return_json_string_auto_content_type() {
        // When using response.json with a string value, Content-Type should be auto-added
        let yaml = r#"
status: 200
json: '{"message": "hello"}'
"#;

        let config: ResponseConfig =
            crate::yaml::from_str(yaml).expect("Failed to parse YAML config");
        let resolved_response = config.into_resolved_response();

        assert_eq!(
            resolved_response.headers.get("Content-Type"),
            Some(&"application/json".to_string()),
            "Content-Type should be auto-added for response.json string"
        );
    }

    #[test]
    fn test_return_json_does_not_override_explicit_content_type() {
        // If user explicitly sets Content-Type, it should not be overridden
        let yaml = r#"
status: 200
headers:
  Content-Type: "application/vnd.api+json"
json:
  message: "hello"
"#;

        let config: ResponseConfig =
            crate::yaml::from_str(yaml).expect("Failed to parse YAML config");
        let resolved_response = config.into_resolved_response();

        assert_eq!(
            resolved_response.headers.get("Content-Type"),
            Some(&"application/vnd.api+json".to_string()),
            "Explicit Content-Type should not be overridden"
        );
    }

    #[test]
    fn test_return_body_no_auto_content_type() {
        // With `text`, Content-Type should NOT be auto-added
        let yaml = r#"
status: 200
text: '{"message": "hello"}'
"#;

        let config: ResponseConfig =
            crate::yaml::from_str(yaml).expect("Failed to parse YAML config");
        let resolved_response = config.into_resolved_response();

        assert!(
            !resolved_response.headers.contains_key("Content-Type"),
            "Content-Type should NOT be added for `text`"
        );
    }
}
