//! MCP protocol binding: binds an [`McpManifest`] (or projected OpenAPI
//! [`OperationTable`]) onto the shared [`World`].

pub mod classify;
pub mod execute;
pub mod prompts;
pub mod resources;

use std::sync::Arc;

use lean_string::LeanString;

use crate::config::serve::Behaviour;
use crate::core::World;
use crate::mcp::manifest::McpManifest;
use crate::spec::bind::plan::RootPlan;
use crate::spec::infer::mcp::entities::correlate_resource_templates;
use crate::spec::infer::mcp::openapi::project_openapi_with_ops;
use crate::spec::infer::openapi::document::OperationTable;

pub use classify::classify_tool;
pub use execute::{BoundTool, ListEnvelopeSlot, McpCoverage, ToolExecutionResponse};
pub use prompts::BoundPrompt;
pub use resources::{BoundResource, BoundResourceTemplate};

/// A complete MCP backend bound to the shared entity [`World`].
pub struct McpBackend {
    pub manifest: Arc<McpManifest>,
    pub world: Arc<World>,
    pub tools: Vec<Arc<BoundTool>>,
    pub resources: Vec<Arc<BoundResource>>,
    pub resource_templates: Vec<Arc<BoundResourceTemplate>>,
    pub prompts: Vec<Arc<BoundPrompt>>,
    pub behaviour: Behaviour,
    coverage: Arc<McpCoverage>,
}

impl McpBackend {
    /// Build an MCP backend from a native [`McpManifest`].
    #[must_use]
    pub fn build(
        manifest: &Arc<McpManifest>,
        world: &Arc<World>,
        behaviour: Behaviour,
    ) -> Self {
        let graph = world.graph();
        let mut coverage = McpCoverage::default();

        let mut plans = Vec::with_capacity(manifest.tools.len());
        for tool in &manifest.tools {
            let plan = classify_tool(tool, &graph);
            coverage.record(tool.name.as_str(), &plan);
            plans.push(plan);
        }
        let coverage = Arc::new(coverage);

        let tools = manifest
            .tools
            .iter()
            .zip(plans)
            .map(|(tool, plan)| {
                Arc::new(BoundTool::new(
                    tool.clone(),
                    plan,
                    Arc::clone(world),
                    behaviour,
                    Arc::clone(&coverage),
                ))
            })
            .collect();

        let resources = manifest
            .resources
            .iter()
            .map(|res| Arc::new(BoundResource::new(res.clone(), Arc::clone(world))))
            .collect();

        let template_bindings = correlate_resource_templates(&manifest.resource_templates, &graph);
        let resource_templates = manifest
            .resource_templates
            .iter()
            .filter_map(|tmpl| {
                let binding = template_bindings
                    .iter()
                    .find(|b| b.uri_template.as_str() == tmpl.uri_template.as_str())
                    .cloned();
                BoundResourceTemplate::new(tmpl.clone(), binding, Arc::clone(world))
                    .ok()
                    .map(Arc::new)
            })
            .collect();

        let prompts = manifest
            .prompts
            .iter()
            .map(|prompt| Arc::new(BoundPrompt::new(prompt.clone())))
            .collect();

        Self {
            manifest: Arc::clone(manifest),
            world: Arc::clone(world),
            tools,
            resources,
            resource_templates,
            prompts,
            behaviour,
            coverage,
        }
    }

    /// Build an MCP backend by projecting an OpenAPI [`OperationTable`] onto the
    /// shared [`World`].
    ///
    /// Uses the OpenAPI REST classifier directly so projected MCP tools bind to
    /// the exact same entities, keys, and envelopes as `serve: rest`.
    #[must_use]
    pub fn from_openapi(
        table: &Arc<OperationTable>,
        world: &Arc<World>,
        behaviour: Behaviour,
    ) -> Self {
        let (manifest, projected) = project_openapi_with_ops(table);
        let manifest = Arc::new(manifest);
        let graph = world.graph();
        let mut coverage = McpCoverage::default();

        let mut plans = Vec::with_capacity(manifest.tools.len());
        for (tool, meta) in manifest.tools.iter().zip(&projected) {
            let mut plan = table
                .operations
                .get(meta.operation_index)
                .map_or(RootPlan::Unclassified, |op| {
                    crate::spec::bind::rest::classify::classify(table, op, &graph)
                });
            // If a top-level array response was wrapped in `{ "items": [...] }` for
            // MCP `outputSchema`, reflect `"items"` as `payload_field`.
            if meta.wrapped_list_output
                && let RootPlan::List {
                    ref mut payload_field,
                    ..
                } = plan
                && payload_field.is_none()
            {
                *payload_field = Some(LeanString::from("items"));
            }
            // Fall back to MCP name-based classification if REST left it unclassified.
            if !plan.is_classified() {
                plan = classify_tool(tool, &graph);
            }
            coverage.record(tool.name.as_str(), &plan);
            plans.push(plan);
        }
        let coverage = Arc::new(coverage);

        let tools = manifest
            .tools
            .iter()
            .zip(plans)
            .map(|(tool, plan)| {
                Arc::new(BoundTool::new(
                    tool.clone(),
                    plan,
                    Arc::clone(world),
                    behaviour,
                    Arc::clone(&coverage),
                ))
            })
            .collect();

        Self {
            manifest,
            world: Arc::clone(world),
            tools,
            resources: Vec::new(),
            resource_templates: Vec::new(),
            prompts: Vec::new(),
            behaviour,
            coverage,
        }
    }

    /// Classification coverage report across all bound tools.
    #[must_use]
    pub fn coverage(&self) -> &Arc<McpCoverage> {
        &self.coverage
    }
}
