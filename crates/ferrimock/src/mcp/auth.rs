//! OAuth 2.1 Protected Resource Metadata (RFC 9728) & Bearer auth enforcement for MCP.

use std::fmt::Write as _;

use http::StatusCode;
use lean_string::LeanString;
use rustc_hash::FxHashMap;
use serde_json::{Value, json};

use crate::ai::{build_json_response, header_get_ci};
use crate::config::mcp::McpAuthConfig;
use crate::types::{
    BodySource, DynamicStreamOutcome, MockDefinition, RequestContext, RequestMatcher,
    ResponseGenerator, SmallVec, UrlPattern,
};

/// Build the RFC 9728 OAuth 2.1 Protected Resource Metadata JSON payload.
#[must_use]
pub fn build_oauth_metadata_json(auth: &McpAuthConfig, mcp_path: &str) -> Value {
    let resource = auth
        .resource
        .clone()
        .unwrap_or_else(|| format!("http://localhost{mcp_path}"));
    let mut obj = serde_json::Map::new();
    obj.insert("resource".to_string(), json!(resource));
    obj.insert(
        "authorization_servers".to_string(),
        json!(auth.authorization_servers),
    );
    obj.insert(
        "bearer_methods_supported".to_string(),
        json!(auth.bearer_methods_supported),
    );
    if !auth.scopes_supported.is_empty() {
        obj.insert("scopes_supported".to_string(), json!(auth.scopes_supported));
    }
    Value::Object(obj)
}

/// Enforce OAuth 2.1 Bearer authentication if configured on `auth`.
///
/// Returns `Some(401 Unauthorized)` with `WWW-Authenticate: Bearer resource_metadata="..."`
/// when authentication fails, or `None` when authorized (or auth is disabled).
#[must_use]
pub fn check_bearer_auth(
    auth: Option<&McpAuthConfig>,
    mcp_path: &str,
    ctx: &RequestContext,
) -> Option<DynamicStreamOutcome> {
    let auth = auth?;
    if !auth.require_bearer {
        return None;
    }

    let token = header_get_ci(&ctx.headers, "authorization")
        .and_then(|val| {
            let trimmed = val.trim();
            trimmed
                .strip_prefix("Bearer ")
                .or_else(|| trimmed.strip_prefix("bearer "))
        })
        .map(str::trim)
        .filter(|t| !t.is_empty());

    let authorized = match token {
        Some(_) if auth.valid_tokens.is_empty() => true,
        Some(t) => auth.valid_tokens.iter().any(|allowed| allowed == t),
        None => false,
    };

    if authorized {
        return None;
    }

    let metadata_url = auth.resource_metadata_url.clone().unwrap_or_else(|| {
        let host = header_get_ci(&ctx.headers, "host").unwrap_or("localhost");
        let suffix = if mcp_path == "/" {
            String::new()
        } else {
            mcp_path.to_string()
        };
        format!("http://{host}/.well-known/oauth-protected-resource{suffix}")
    });

    let mut challenge = format!("Bearer resource_metadata=\"{metadata_url}\"");
    if !auth.scopes_supported.is_empty() {
        let _ = write!(challenge, ", scope=\"{}\"", auth.scopes_supported.join(" "));
    }

    let mut headers = FxHashMap::default();
    headers.insert("www-authenticate".to_string(), challenge);
    let body = json!({
        "error": "invalid_token",
        "error_description": "A valid OAuth 2.1 Bearer token is required to access this MCP resource.",
    });
    Some(build_json_response(
        StatusCode::UNAUTHORIZED,
        headers,
        &body,
    ))
}

/// Build the companion OAuth 2.1 RFC 9728 Protected Resource Metadata mock
/// (`GET /.well-known/oauth-protected-resource` and
/// `GET /.well-known/oauth-protected-resource<mcp_path>`).
#[must_use]
pub fn build_oauth_mock_definition(
    template: &MockDefinition,
    auth: &McpAuthConfig,
    mcp_path: &str,
) -> MockDefinition {
    let metadata_json = build_oauth_metadata_json(auth, mcp_path);

    let mut url_patterns = SmallVec::new();
    url_patterns.push(UrlPattern::Exact(
        "/.well-known/oauth-protected-resource".to_string(),
    ));
    if mcp_path != "/" && mcp_path.starts_with('/') {
        url_patterns.push(UrlPattern::Exact(format!(
            "/.well-known/oauth-protected-resource{mcp_path}"
        )));
    }

    let mut methods = SmallVec::new();
    methods.push(http::Method::GET);

    let request = RequestMatcher {
        methods,
        host: template.request.host.clone(),
        url_patterns,
        ..RequestMatcher::default()
    };

    let response = ResponseGenerator::new(
        StatusCode::OK,
        BodySource::inline(metadata_json.to_string()),
    )
    .with_header("content-type", "application/json");

    MockDefinition {
        id: LeanString::from(format!("{}#oauth-protected-resource", template.id)),
        priority: template.priority,
        enabled: template.enabled,
        once: false,
        times: None,
        chaos: None,
        scope: template.scope.clone(),
        source_file: template.source_file.clone(),
        request_transforms: None,
        request,
        response,
        vars: template.vars.clone(),
        streaming: None,
    }
}
