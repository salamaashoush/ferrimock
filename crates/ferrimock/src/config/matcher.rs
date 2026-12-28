//! Request matching configuration

use super::ai::AiMatchConfig;
use super::mcp::McpMatchConfig;
use super::patterns::{is_valid_http_method, parse_url};
use crate::types::{
    BodyMatcher, HeaderMatcher, HostMatcher, QueryMatcher, RequestMatcher, SmallVec, UrlPattern,
};
use http::Method;
use http::header::HeaderName;
use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};
use std::str::FromStr;

/// Which requests a mock is for.
///
/// ```yaml
/// match: GET /users/:id
/// match: { method: [GET, HEAD], url: /users/:id, query: { full: "true" } }
/// ```
#[derive(Debug, Clone, Default)]
pub struct MatchConfig {
    /// Any of these, and any at all where there are none.
    pub methods: Vec<String>,
    pub urls: Vec<String>,
    /// `api.example.com`, `*.example.com` or `~^api\.`
    pub host: Option<String>,
    pub headers: FxHashMap<String, HeaderMatchConfig>,
    pub query: FxHashMap<String, String>,
    /// What the body has. A form and its files are in it as `form` and `files`.
    pub body: FxHashMap<String, serde_json::Value>,
    pub graphql: Option<GraphQLMatchConfig>,
    pub mcp: Option<McpMatchConfig>,
    pub ai: Option<AiMatchConfig>,
}

/// One, or a list of them.
#[derive(Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(untagged)]
enum OneOrMore {
    One(String),
    More(Vec<String>),
}

impl OneOrMore {
    fn of(mut held: Vec<String>) -> Option<Self> {
        match held.len() {
            0 => None,
            1 => held.pop().map(Self::One),
            _ => Some(Self::More(held)),
        }
    }

    fn all(held: Option<Self>) -> Vec<String> {
        match held {
            None => Vec::new(),
            Some(Self::One(one)) => vec![one],
            Some(Self::More(more)) => more,
        }
    }
}

/// A file of a form.
#[cfg(feature = "schema")]
#[derive(schemars::JsonSchema)]
#[schemars(untagged)]
#[expect(
    dead_code,
    reason = "says what the field looks like, and is never built"
)]
enum FileSchema {
    Any(bool),
    One {
        /// Name of the file, or `~regex`
        name: Option<String>,
        /// Media type, such as `image/png` or `image/*`
        r#type: Option<String>,
        /// At least so large, such as `5MB`
        min_size: Option<String>,
        /// At most so large, such as `5MB`
        max_size: Option<String>,
    },
}

/// A match as a file has it.
#[derive(Default, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(default)]
struct MatchWritten {
    /// `GET`, or a list
    #[serde(skip_serializing_if = "Option::is_none")]
    method: Option<OneOrMore>,
    /// `/users/:id`, `/files/**`, `https://api.example.com/users`, `~^/v[12]/`, or
    /// a list
    #[serde(skip_serializing_if = "Option::is_none")]
    url: Option<OneOrMore>,
    /// `api.example.com`, `*.example.com` or `~regex`
    #[serde(skip_serializing_if = "Option::is_none")]
    host: Option<String>,
    #[serde(skip_serializing_if = "FxHashMap::is_empty")]
    #[allow(clippy::disallowed_types)]
    #[cfg_attr(
        feature = "schema",
        schemars(with = "std::collections::HashMap<String, serde_json::Value>")
    )]
    headers: FxHashMap<String, HeaderMatchConfig>,
    /// Text, `~regex`, `?` for any and `!` for none
    #[serde(skip_serializing_if = "FxHashMap::is_empty")]
    #[allow(clippy::disallowed_types)]
    #[cfg_attr(
        feature = "schema",
        schemars(with = "std::collections::HashMap<String, String>")
    )]
    query: FxHashMap<String, String>,
    /// By JSONPath (`$.user.id`), `~regex` or `@text`
    #[serde(skip_serializing_if = "FxHashMap::is_empty")]
    #[allow(clippy::disallowed_types)]
    #[cfg_attr(
        feature = "schema",
        schemars(with = "std::collections::HashMap<String, serde_json::Value>")
    )]
    body: FxHashMap<String, serde_json::Value>,
    /// Fields of a form, by name: text, `~regex`, or `*` for any
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(
        feature = "schema",
        schemars(with = "Option<std::collections::BTreeMap<String, serde_json::Value>>")
    )]
    form: Option<serde_json::Value>,
    /// Files of a form, by the name of their field, or `*` for any field
    #[serde(skip_serializing_if = "Option::is_none")]
    #[cfg_attr(
        feature = "schema",
        schemars(with = "Option<std::collections::BTreeMap<String, FileSchema>>")
    )]
    files: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    graphql: Option<GraphQLMatchConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    mcp: Option<McpMatchConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ai: Option<AiMatchConfig>,
}

impl MatchConfig {
    /// `GET /users/:id`
    fn from_line(line: &str) -> Result<Self, String> {
        let line = line.trim();
        let (method, url) = match line.split_once(char::is_whitespace) {
            Some((method, url)) if is_valid_http_method(method) => (Some(method), url.trim()),
            _ => (None, line),
        };
        if url.is_empty() || (method.is_none() && !url.starts_with(['/', '~', '*', 'h'])) {
            return Err(format!(
                "`{line}` is no request: write a method and a URL, as in `GET /users/:id`"
            ));
        }
        Ok(Self {
            methods: method.into_iter().map(str::to_string).collect(),
            urls: vec![url.to_string()],
            ..Self::default()
        })
    }
}

impl<'de> Deserialize<'de> for MatchConfig {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Reader;

        impl<'de> serde::de::Visitor<'de> for Reader {
            type Value = MatchConfig;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("`GET /users/:id`, or a mapping with `method`, `url` and the like")
            }

            fn visit_str<E: serde::de::Error>(self, line: &str) -> Result<MatchConfig, E> {
                MatchConfig::from_line(line).map_err(E::custom)
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                map: A,
            ) -> Result<MatchConfig, A::Error> {
                let written =
                    MatchWritten::deserialize(serde::de::value::MapAccessDeserializer::new(map))?;
                let mut body = written.body;
                for (name, held) in [("form", written.form), ("files", written.files)] {
                    if let Some(held) = held {
                        body.insert(name.to_string(), held);
                    }
                }
                Ok(MatchConfig {
                    methods: OneOrMore::all(written.method),
                    urls: OneOrMore::all(written.url),
                    host: written.host,
                    headers: written.headers,
                    query: written.query,
                    body,
                    graphql: written.graphql,
                    mcp: written.mcp,
                    ai: written.ai,
                })
            }
        }

        deserializer.deserialize_any(Reader)
    }
}

impl Serialize for MatchConfig {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut body = self.body.clone();
        let written = MatchWritten {
            method: OneOrMore::of(self.methods.clone()),
            url: OneOrMore::of(self.urls.clone()),
            host: self.host.clone(),
            headers: self.headers.clone(),
            query: self.query.clone(),
            form: body.remove("form"),
            files: body.remove("files"),
            body,
            graphql: self.graphql.clone(),
            mcp: self.mcp.clone(),
            ai: self.ai.clone(),
        };
        // Most mocks are for a method and a path, which is one line.
        if let (Some(OneOrMore::One(method)), Some(OneOrMore::One(url))) =
            (&written.method, &written.url)
        {
            let has_more = written.host.is_some()
                || !written.headers.is_empty()
                || !written.query.is_empty()
                || !written.body.is_empty()
                || written.form.is_some()
                || written.files.is_some()
                || written.graphql.is_some()
                || written.mcp.is_some()
                || written.ai.is_some();
            let line = format!("{method} {url}");
            if !has_more && Self::from_line(&line).is_ok() {
                return serializer.serialize_str(&line);
            }
        }
        written.serialize(serializer)
    }
}

#[cfg(feature = "schema")]
impl schemars::JsonSchema for MatchConfig {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "MatchConfig".into()
    }

    fn json_schema(generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
        let written = generator.subschema_for::<MatchWritten>();
        schemars::json_schema!({
            "description": "Which requests a mock is for: `GET /users/:id`, or all that there is to say",
            "anyOf": [
                { "type": "string", "description": "A method and a URL, as in `GET /users/:id`" },
                written,
            ],
        })
    }
}

impl MatchConfig {
    /// Convert to a RequestMatcher
    pub fn into_request_matcher(self) -> crate::Result<RequestMatcher> {
        // Parse methods
        let methods: Result<SmallVec<[Method; 2]>, _> = self
            .methods
            .iter()
            .map(|m| Method::from_str(m).map_err(|e| crate::mp_err!("Invalid method '{m}': {e}")))
            .collect();
        let mut methods = methods?;

        let mut hosts: SmallVec<[String; 1]> = SmallVec::new();
        let mut url_patterns: SmallVec<[UrlPattern; 1]> = SmallVec::new();
        for url in &self.urls {
            let (host, pattern) = parse_url(url)?;
            hosts.extend(host.map(str::to_string));
            url_patterns.push(pattern);
        }

        // Parse header matchers
        let header_matchers: SmallVec<[HeaderMatcher; 2]> = self
            .headers
            .into_iter()
            .map(|(name, config)| {
                let header_name = HeaderName::from_str(&name)
                    .map_err(|e| crate::mp_err!("Invalid header name '{name}': {e}"))?;
                config.into_header_matcher(header_name)
            })
            .collect::<Result<_, crate::FerrimockError>>()?;

        // First-class host matcher: explicit `host` field wins, otherwise
        // preserve all hosts extracted from absolute URL patterns (single host
        // -> `HostMatcher::Exact`, multiple distinct hosts -> `HostMatcher::AnyOf`).
        // Keeping host separate from `header_matchers` lets the routing
        // snapshot resolve `(host, path)` in O(1) without tripping the
        // conditional-matcher slow path.
        let host = if let Some(raw_host) = self.host {
            Some(
                HostMatcher::parse(&raw_host)
                    .map_err(|e| crate::mp_err!("Invalid host pattern '{raw_host}': {e}"))?,
            )
        } else if !hosts.is_empty()
            && !header_matchers
                .iter()
                .any(|m| m.name == ::http::header::HOST)
        {
            HostMatcher::any_of(hosts.iter().map(|h| HostMatcher::exact(h)))
        } else {
            None
        };

        // Parse query parameter matchers from the query map with inline syntax support
        let query_matchers: crate::Result<SmallVec<[QueryMatcher; 2]>> = self
            .query
            .into_iter()
            .map(|(name, value)| {
                if let Some(regex_pattern) = value.strip_prefix('~') {
                    QueryMatcher::regex(name, regex_pattern)
                        .map_err(|e| crate::mp_err!("Invalid query regex: {e}"))
                } else if value == "?" {
                    Ok(QueryMatcher::present(name))
                } else if value == "!" {
                    Ok(QueryMatcher::absent(name))
                } else {
                    Ok(QueryMatcher::exact(name, value))
                }
            })
            .collect();
        let query_matchers = query_matchers?;

        // Parse body matcher
        let body_matcher = (!self.body.is_empty())
            .then(|| body_matcher(&self.body))
            .transpose()?;

        // Parse GraphQL matcher
        let graphql_matcher = self
            .graphql
            .map(GraphQLMatchConfig::into_graphql_matcher)
            .transpose()?;

        // Parse MCP matcher
        let mcp_matcher = self.mcp.map(McpMatchConfig::into_mcp_matcher).transpose()?;

        // Parse AI matcher
        let ai_matcher = self.ai.map(AiMatchConfig::into_ai_matcher).transpose()?;

        // Auto-default methods to [POST] when mcp or ai matcher is set and no explicit method was given.
        if methods.is_empty() && (mcp_matcher.is_some() || ai_matcher.is_some()) {
            methods.push(Method::POST);
        }

        Ok(RequestMatcher {
            methods,
            host,
            url_patterns,
            header_matchers,
            query_matchers,
            body_matcher,
            graphql_matcher,
            mcp_matcher,
            ai_matcher,
        })
    }
}

/// Header matching configuration - inline syntax only
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(untagged)]
pub enum HeaderMatchConfig {
    /// String value with inline syntax support:
    /// - Plain string: exact match
    /// - ~pattern: regex match
    /// - ?: header must be present
    /// - !: header must be absent
    Exact(String),
}

impl HeaderMatchConfig {
    pub fn into_header_matcher(self, name: HeaderName) -> crate::Result<HeaderMatcher> {
        match self {
            HeaderMatchConfig::Exact(value) => {
                // Check for inline matcher syntax prefixes
                if let Some(regex_pattern) = value.strip_prefix('~') {
                    // ~pattern = regex match
                    HeaderMatcher::regex(name, regex_pattern)
                        .map_err(|e| crate::mp_err!("Invalid header regex: {e}"))
                } else if value == "?" {
                    // ? = header must be present
                    Ok(HeaderMatcher::present(name))
                } else if value == "!" {
                    // ! = header must be absent
                    Ok(HeaderMatcher::absent(name))
                } else {
                    // Plain string = exact match
                    Ok(HeaderMatcher::exact(name, value))
                }
            }
        }
    }
}

/// What a body has to have: `$.path` with its value, `~regex`, `@text`, and the
/// `form` and `files` of one that is a form.
fn body_matcher(asked: &FxHashMap<String, serde_json::Value>) -> crate::Result<BodyMatcher> {
    let mut matchers: Vec<BodyMatcher> = Vec::with_capacity(asked.len());
    if asked.contains_key("form") || asked.contains_key("files") {
        let mut form = crate::uploads::FormMatcher::default();
        if let Some(fields) = asked.get("form") {
            form = form.with_fields(fields)?;
        }
        if let Some(files) = asked.get("files") {
            form = form.with_files(files)?;
        }
        matchers.push(BodyMatcher::Form(form));
    }
    for (key, value) in asked {
        if key == "form" || key == "files" {
            continue;
        }
        if let Some(pattern) = key.strip_prefix('~') {
            matchers.push(
                BodyMatcher::regex(pattern)
                    .map_err(|e| crate::mp_err!("Invalid regex pattern: {e}"))?,
            );
        } else if let Some(text) = key.strip_prefix('@') {
            matchers.push(BodyMatcher::contains(text));
        } else if key.starts_with('$') {
            matchers.push(BodyMatcher::json_path(key.clone(), value.clone()));
        } else {
            return Err(crate::mp_err!(
                "`body` has no `{key}`: it takes a JSONPath such as `$.id`, `~regex` or `@text`"
            ));
        }
    }
    if matchers.len() == 1 {
        matchers
            .pop()
            .ok_or_else(|| crate::mp_err!("`body` asks for nothing"))
    } else {
        Ok(BodyMatcher::all(matchers))
    }
}

/// A name, or after `~` a regular expression for one.
fn operation_named(name: Option<String>) -> crate::Result<(Option<String>, Option<regex::Regex>)> {
    let Some(pattern) = name.as_deref().and_then(|name| name.strip_prefix('~')) else {
        return Ok((name, None));
    };
    let regex = regex::Regex::new(pattern)
        .map_err(|e| crate::mp_err!("Invalid operation name regex '{pattern}': {e}"))?;
    Ok((None, Some(regex)))
}

/// GraphQL matcher configuration
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(untagged)]
pub enum GraphQLMatchConfig {
    /// Simple string: operation name or type shorthand
    /// - "GetUser" → matches operation name
    /// - "query" → matches any query
    /// - "mutation" → matches any mutation
    /// - "*" → matches any GraphQL operation
    Simple(String),

    /// Boolean value for introspection matching
    /// - true → matches any introspection query
    Boolean(bool),

    /// Structured object with operation details
    Structured {
        /// Operation name
        #[serde(skip_serializing_if = "Option::is_none")]
        operation: Option<String>,

        /// Specific query operation name
        #[serde(skip_serializing_if = "Option::is_none")]
        query: Option<String>,

        /// Specific mutation operation name
        #[serde(skip_serializing_if = "Option::is_none")]
        mutation: Option<String>,

        /// Specific subscription operation name
        #[serde(skip_serializing_if = "Option::is_none")]
        subscription: Option<String>,

        /// Introspection matcher
        /// - true or "true" → match any introspection
        /// - "schema" → match __schema queries
        /// - "type" → match __type queries
        /// - "typename" → match __typename queries
        /// - "*" → match any introspection (same as true)
        #[serde(skip_serializing_if = "Option::is_none")]
        introspection: Option<IntrospectionMatchConfig>,

        /// Variable matchers (flat map for nested paths)
        /// Example: { "id": "123", "input.role": "admin" }
        #[serde(default, skip_serializing_if = "FxHashMap::is_empty")]
        #[allow(clippy::disallowed_types)]
        #[cfg_attr(
            feature = "schema",
            schemars(with = "std::collections::HashMap<String, serde_json::Value>")
        )]
        variables: FxHashMap<String, serde_json::Value>,
    },
}

/// Introspection match configuration
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(untagged)]
pub enum IntrospectionMatchConfig {
    /// Boolean: true = match any introspection
    Bool(bool),
    /// String: "schema", "type", "typename", "*"
    String(String),
}

impl IntrospectionMatchConfig {
    pub fn into_introspection_matcher(self) -> Option<crate::types::IntrospectionMatcher> {
        match self {
            IntrospectionMatchConfig::Bool(true) => Some(crate::types::IntrospectionMatcher::Any),
            IntrospectionMatchConfig::Bool(false) => None,
            IntrospectionMatchConfig::String(s) => match s.as_str() {
                "true" | "*" => Some(crate::types::IntrospectionMatcher::Any),
                "schema" => Some(crate::types::IntrospectionMatcher::Schema),
                "type" => Some(crate::types::IntrospectionMatcher::Type),
                "typename" => Some(crate::types::IntrospectionMatcher::TypeName),
                _ => None,
            },
        }
    }
}

impl GraphQLMatchConfig {
    pub fn into_graphql_matcher(self) -> crate::Result<crate::types::GraphQLMatcher> {
        use crate::types::{GraphQLMatcher, GraphQLOperationType};

        match self {
            // Boolean syntax (for introspection)
            GraphQLMatchConfig::Boolean(true) => {
                // match.graphql = true → match any introspection
                Ok(GraphQLMatcher {
                    operation_name_regex: None,
                    operation_name: None,
                    operation_type: None,
                    match_any: false,
                    variable_matchers: FxHashMap::default(),
                    introspection_matcher: Some(crate::types::IntrospectionMatcher::Any),
                })
            }
            GraphQLMatchConfig::Boolean(false) => {
                Err(crate::mp_err!("match.graphql = false is invalid"))
            }

            // Simple string syntax
            GraphQLMatchConfig::Simple(s) => match s.as_str() {
                "*" => {
                    // Match any GraphQL operation
                    Ok(GraphQLMatcher {
                        operation_name_regex: None,
                        operation_name: None,
                        operation_type: None,
                        match_any: true,
                        variable_matchers: FxHashMap::default(),
                        introspection_matcher: None,
                    })
                }
                "query" => {
                    // Match any query
                    Ok(GraphQLMatcher {
                        operation_name_regex: None,
                        operation_name: None,
                        operation_type: Some(GraphQLOperationType::Query),
                        match_any: false,
                        variable_matchers: FxHashMap::default(),
                        introspection_matcher: None,
                    })
                }
                "mutation" => {
                    // Match any mutation
                    Ok(GraphQLMatcher {
                        operation_name_regex: None,
                        operation_name: None,
                        operation_type: Some(GraphQLOperationType::Mutation),
                        match_any: false,
                        variable_matchers: FxHashMap::default(),
                        introspection_matcher: None,
                    })
                }
                "subscription" => {
                    // Match any subscription
                    Ok(GraphQLMatcher {
                        operation_name_regex: None,
                        operation_name: None,
                        operation_type: Some(GraphQLOperationType::Subscription),
                        match_any: false,
                        variable_matchers: FxHashMap::default(),
                        introspection_matcher: None,
                    })
                }
                operation_name => {
                    // Match specific operation name (any type)
                    let (operation_name, operation_name_regex) =
                        operation_named(Some(operation_name.to_string()))?;
                    Ok(GraphQLMatcher {
                        operation_name_regex,
                        operation_name,
                        operation_type: None,
                        match_any: false,
                        variable_matchers: FxHashMap::default(),
                        introspection_matcher: None,
                    })
                }
            },

            // Structured syntax
            GraphQLMatchConfig::Structured {
                operation,
                query,
                mutation,
                subscription,
                introspection,
                variables,
            } => {
                // Parse introspection matcher if present
                let introspection_matcher =
                    introspection.and_then(IntrospectionMatchConfig::into_introspection_matcher);

                // Priority: specific type fields > operation field
                // Handle wildcard "*" specially - it means match any operation of that type
                let (operation_name, operation_type) = if let Some(query_name) = query {
                    if query_name == "*" {
                        (None, Some(GraphQLOperationType::Query))
                    } else {
                        (Some(query_name), Some(GraphQLOperationType::Query))
                    }
                } else if let Some(mutation_name) = mutation {
                    if mutation_name == "*" {
                        (None, Some(GraphQLOperationType::Mutation))
                    } else {
                        (Some(mutation_name), Some(GraphQLOperationType::Mutation))
                    }
                } else if let Some(subscription_name) = subscription {
                    if subscription_name == "*" {
                        (None, Some(GraphQLOperationType::Subscription))
                    } else {
                        (
                            Some(subscription_name),
                            Some(GraphQLOperationType::Subscription),
                        )
                    }
                } else if let Some(operation_name) = operation {
                    (Some(operation_name), None)
                } else {
                    (None, None)
                };

                let (operation_name, operation_name_regex) = operation_named(operation_name)?;

                // Require at least operation name/type, variables, or introspection
                if operation_name.is_none()
                    && operation_name_regex.is_none()
                    && operation_type.is_none()
                    && variables.is_empty()
                    && introspection_matcher.is_none()
                {
                    return Err(
            "GraphQL matcher requires at least operation name, type, variables, or introspection".to_string().into(),
          );
                }

                Ok(GraphQLMatcher {
                    operation_name_regex,
                    operation_name,
                    operation_type,
                    match_any: false,
                    variable_matchers: variables,
                    introspection_matcher,
                })
            }
        }
    }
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

    /// It was compared as text, `~` and all, and matched nothing.
    #[test]
    fn a_graphql_operation_can_be_named_by_a_regular_expression() {
        for asked in [
            r#""~^Create""#,
            r#"{ mutation: "~^Create" }"#,
            r#"{ operation: "~^Create" }"#,
        ] {
            let yaml = format!("url: /graphql\ngraphql: {asked}\n");
            let config: MatchConfig = crate::yaml::from_str(&yaml).unwrap();
            let matcher = config.into_request_matcher().unwrap();
            let matcher = matcher.graphql_matcher.unwrap();
            assert!(matcher.operation_name.is_none(), "{asked}");
            assert!(matcher.operation_name_regex.unwrap().is_match("CreateUser"));
        }
        let config: MatchConfig = crate::yaml::from_str("graphql: '~['").unwrap();
        assert!(config.into_request_matcher().is_err());
    }

    #[test]
    fn test_header_match_simple() {
        let yaml = r#"
url:
  - "/test"
headers:
  content-type: "application/json"
"#;

        let config: MatchConfig = crate::yaml::from_str(yaml).expect("Failed to parse YAML config");
        let matcher = config
            .into_request_matcher()
            .expect("Failed to convert to request matcher");

        assert_eq!(matcher.header_matchers.len(), 1);
    }

    #[test]
    fn test_body_matcher_contains() {
        let mut body_map = FxHashMap::default();
        body_map.insert("@test".to_string(), serde_json::Value::Bool(true));

        let config = MatchConfig {
            body: body_map,
            ..MatchConfig::default()
        };

        let matcher = config
            .into_request_matcher()
            .expect("Failed to convert to request matcher");
        assert!(matcher.body_matcher.is_some());
        assert!(
            matcher
                .body_matcher
                .expect("body_matcher should exist")
                .matches(b"this is a test", None)
        );
    }

    #[test]
    fn test_body_matcher_regex() {
        let mut body_map = FxHashMap::default();
        body_map.insert(
            r"~\d{3}-\d{3}-\d{4}".to_string(),
            serde_json::Value::Bool(true),
        );

        let config = MatchConfig {
            body: body_map,
            ..MatchConfig::default()
        };

        let matcher = config
            .into_request_matcher()
            .expect("Failed to convert to request matcher");
        assert!(matcher.body_matcher.is_some());
        assert!(
            matcher
                .body_matcher
                .expect("body_matcher should exist")
                .matches(b"Phone: 123-456-7890", None)
        );
    }

    #[test]
    fn test_body_matcher_json_path() {
        let mut body_map = FxHashMap::default();
        body_map.insert(
            "$.user.name".to_string(),
            serde_json::Value::String("John".to_string()),
        );

        let config = MatchConfig {
            body: body_map,
            ..MatchConfig::default()
        };

        let matcher = config
            .into_request_matcher()
            .expect("Failed to convert to request matcher");
        assert!(matcher.body_matcher.is_some());
        assert!(
            matcher
                .body_matcher
                .expect("body_matcher should exist")
                .matches(br#"{"user":{"name":"John"}}"#, None)
        );
    }

    #[test]
    fn test_multiple_absolute_urls_preserve_all_hosts() {
        let config = MatchConfig {
            methods: vec!["GET".to_string()],
            urls: vec![
                "https://api-a.example.com/v1/items".to_string(),
                "https://api-b.example.com/v1/items".to_string(),
            ],
            ..MatchConfig::default()
        };

        let matcher = config
            .into_request_matcher()
            .expect("multi-host request config should parse");
        let host = matcher
            .host
            .expect("hosts from 2+ absolute URLs must be preserved, not silently dropped");
        assert!(host.matches("api-a.example.com"));
        assert!(host.matches("api-b.example.com"));
        assert!(!host.matches("api-c.example.com"));
        assert_eq!(matcher.url_patterns.len(), 2);
    }
}
