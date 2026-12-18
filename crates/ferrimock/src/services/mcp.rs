//! MCP service layer — pure execution logic for MCP introspection, stdio serving,
//! and capability catalog listing without CLI/UI coupling.

use std::collections::BTreeSet;
use std::path::Path;

use serde::Serialize;
use tokio::io::{AsyncBufRead, AsyncWrite};

use crate::engine::{MockMatcher, MockRegistry};
use crate::mcp::http::extract_mcp_endpoint_key;
use crate::mcp::protocol::{McpPromptDef, McpResourceDef, McpResourceTemplateDef, McpToolDef};
use crate::mcp::stdio::{StdioServeOptions, serve_stdio as run_stdio_transport};

#[cfg(feature = "upstream-relay")]
use crate::mcp::introspect::{IntrospectOptions, introspect_server};
#[cfg(feature = "upstream-relay")]
use crate::mcp::manifest::McpManifest;

/// Input for listing MCP endpoints and capabilities defined in a mocks directory or file.
#[derive(Debug, Clone, Default)]
pub struct McpListInput {
    /// Directory containing mock collections (YAML/JSON).
    pub mocks_dir: Option<String>,
    /// Specific mock collection file to load.
    pub mock_file: Option<String>,
    /// Optional endpoint path filter (e.g. `"/mcp"`).
    pub url: Option<String>,
}

/// Summary of one MCP endpoint discovered in a loaded [`MockRegistry`].
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct McpEndpointSummary {
    pub endpoint_path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub host: Option<String>,
    pub server_name: String,
    pub server_version: String,
    pub mock_count: usize,
    pub tools: Vec<McpToolDef>,
    pub resources: Vec<McpResourceDef>,
    pub resource_templates: Vec<McpResourceTemplateDef>,
    pub prompts: Vec<McpPromptDef>,
}

/// Output of [`list`].
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct McpListOutput {
    pub endpoints: Vec<McpEndpointSummary>,
    pub total_mocks: usize,
}

/// Input for serving MCP mocks over newline-delimited JSON stdio.
#[derive(Debug, Clone)]
pub struct McpStdioInput {
    /// Directory containing mock collections.
    pub mocks_dir: Option<String>,
    /// Specific mock collection file to load.
    pub mock_file: Option<String>,
    /// Virtual endpoint path to match against the registry (default `"/mcp"`).
    pub endpoint_path: String,
    /// Optional virtual `Host` header.
    pub host: Option<String>,
    /// Optional initial virtual session ID.
    pub session_id: String,
}

impl Default for McpStdioInput {
    fn default() -> Self {
        Self {
            mocks_dir: None,
            mock_file: None,
            endpoint_path: "/mcp".to_string(),
            host: None,
            session_id: String::new(),
        }
    }
}

/// Load a [`MockRegistry`] from an optional directory and/or single mock file.
pub async fn load_mcp_registry(
    mocks_dir: Option<&str>,
    mock_file: Option<&str>,
) -> crate::Result<MockRegistry> {
    let registry = MockRegistry::new();

    if let Some(dir) = mocks_dir {
        let _ = registry.load_from_directory(dir).await?;
    } else if mock_file.is_none() {
        let default_dir =
            std::env::var("MOCKS_DIR").unwrap_or_else(|_| "mocks/collections".to_string());
        if Path::new(&default_dir).exists() {
            let _ = registry.load_from_directory(&default_dir).await?;
        }
    }

    if let Some(file) = mock_file {
        let _ = registry.load_collection_file(Path::new(file)).await?;
    }

    Ok(registry)
}

/// List all MCP endpoints and their merged tools/resources/templates/prompts
/// from a mocks directory or file.
pub async fn list(input: McpListInput) -> crate::Result<McpListOutput> {
    let registry =
        load_mcp_registry(input.mocks_dir.as_deref(), input.mock_file.as_deref()).await?;
    Ok(summarize_registry(&registry, input.url.as_deref()))
}

/// Summarize all MCP endpoints currently mounted inside `registry`.
#[must_use]
pub fn summarize_registry(registry: &MockRegistry, url_filter: Option<&str>) -> McpListOutput {
    let all_mocks = registry.get_all_mocks();
    let total_mocks = all_mocks.len();

    let mut endpoint_keys: BTreeSet<(Option<String>, String)> = BTreeSet::new();
    let mut mock_counts: rustc_hash::FxHashMap<(Option<String>, String), usize> =
        rustc_hash::FxHashMap::default();

    for mock in &all_mocks {
        if mock.request.mcp_matcher.is_none() {
            continue;
        }
        let (key, path) = extract_mcp_endpoint_key(&mock.request);
        if let Some(filter) = url_filter
            && path != filter
        {
            continue;
        }
        let pair = (key.host.as_deref().map(str::to_string), path);
        *mock_counts.entry(pair.clone()).or_insert(0) += 1;
        endpoint_keys.insert(pair);
    }

    let sessions = registry.mcp_sessions();
    let mut endpoints = Vec::with_capacity(endpoint_keys.len());
    for (host, path) in endpoint_keys {
        let policy = sessions.policy_for(host.as_deref(), &path);
        let tools = sessions.merged_tools(host.as_deref(), &path);
        let resources = sessions.merged_resources(host.as_deref(), &path);
        let resource_templates = sessions.merged_resource_templates(host.as_deref(), &path);
        let prompts = sessions.merged_prompts(host.as_deref(), &path);
        let mock_count = mock_counts
            .get(&(host.clone(), path.clone()))
            .copied()
            .unwrap_or(0);

        endpoints.push(McpEndpointSummary {
            endpoint_path: path,
            host,
            server_name: policy.server_name.clone(),
            server_version: policy.server_version.clone(),
            mock_count,
            tools,
            resources,
            resource_templates,
            prompts,
        });
    }

    McpListOutput {
        endpoints,
        total_mocks,
    }
}

/// Load mocks from `input` and serve MCP over `reader`/`writer` stdio transport.
pub async fn serve_stdio<R, W>(input: McpStdioInput, reader: R, writer: W) -> crate::Result<()>
where
    R: AsyncBufRead + Unpin,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let registry =
        load_mcp_registry(input.mocks_dir.as_deref(), input.mock_file.as_deref()).await?;
    let matcher = MockMatcher::new(registry);
    let opts = StdioServeOptions {
        endpoint_path: input.endpoint_path,
        host: input.host,
        session_id: input.session_id,
    };
    run_stdio_transport(matcher, reader, writer, opts).await
}

/// Introspect a live MCP Streamable HTTP server into an [`McpManifest`].
#[cfg(feature = "upstream-relay")]
pub async fn introspect(opts: &IntrospectOptions) -> crate::Result<McpManifest> {
    introspect_server(opts).await
}
