//! MCP front end: turns an [`crate::mcp::manifest::McpManifest`] into an
//! [`crate::core::world::model::EntityGraph`] and projects OpenAPI
//! [`crate::spec::infer::openapi::OperationTable`] documents into MCP
//! manifests.

pub mod entities;
pub mod openapi;

pub use entities::{
    McpInference, ResourceBinding, correlate_resource_templates, json_schema_to_value_spec,
    singularize, to_entity_graph, to_pascal_case, to_snake_case,
};
pub use openapi::{ProjectedTool, project_openapi_to_mcp, project_openapi_with_ops};
