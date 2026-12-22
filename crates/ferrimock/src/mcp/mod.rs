//! First-class Model Context Protocol (MCP) protocol kernel.
//!
//! Transport-agnostic JSON-RPC 2.0 + MCP `2026-07-28` ([`modern`](crate::mcp::modern)) and `2025-11-25` /
//! `2025-06-18` / `2025-03-26` protocol primitives, registry-scoped session store, OAuth 2.1 RFC 9728 metadata,
//! manifest parser, dispatcher, and Streamable HTTP adapter.

pub mod auth;
pub mod dispatcher;
pub mod http;
#[cfg(feature = "upstream-relay")]
pub mod introspect;
pub mod manifest;
pub mod modern;
pub mod protocol;
pub mod session;
pub mod stdio;

/// The MCP revision without sessions. See [`modern`].
pub const MODERN_PROTOCOL_VERSION: &str = "2026-07-28";

/// Supported MCP revisions that begin with `initialize` (newest first).
pub const SUPPORTED_PROTOCOL_VERSIONS: [&str; 3] = ["2025-11-25", "2025-06-18", "2025-03-26"];

/// The version `initialize` settles on when a client asks for an unknown one.
pub const DEFAULT_PROTOCOL_VERSION: &str = "2025-11-25";

pub use auth::{build_oauth_metadata_json, build_oauth_mock_definition, check_bearer_auth};
pub use dispatcher::McpDispatcher;
pub use http::{McpInvocationDriver, build_lifecycle_handler, expand_inline_mcp};
pub use manifest::McpManifest;
pub use protocol::{
    ERR_INTERNAL, ERR_INVALID_PARAMS, ERR_INVALID_REQUEST, ERR_METHOD_NOT_FOUND, ERR_PARSE,
    ERR_RESOURCE_NOT_FOUND, ERR_SERVER, ERR_SESSION_NOT_FOUND, JsonRpcEnvelope, McpPromptArgDef,
    McpPromptDef, McpResourceDef, McpResourceTemplateDef, McpTaskState, McpTaskStatus,
    McpToolAnnotations, McpToolDef, McpToolExecution, McpToolResult, id_to_key, json_rpc_error,
    json_rpc_result,
};
pub use session::{
    McpCatalogContribution, McpCatalogContributor, McpEndpointGuard, McpEndpointKey,
    McpEndpointPolicy, McpSession, McpSessionStore, McpTaskCancelError, McpTaskStore,
};
