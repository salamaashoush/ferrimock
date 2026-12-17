//! MCP manifest parser supporting all 3 canonical document shapes:
//!
//! 1. **Introspection snapshot** (`*.mcp.json` / `*.mcp.yaml`):
//!    `{ serverInfo, protocolVersion, instructions, tools, resources, resourceTemplates, prompts }`
//! 2. **Official MCP Registry `server.json`**:
//!    `{ name, version, description, packages, remotes, tools?, ... }` (or `{ server: { ... } }`)
//! 3. **Tool-list-only**:
//!    `{ tools: [...] }` or bare JSON array `[ { name, inputSchema, ... }, ... ]`

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::mcp::protocol::{
    McpPromptDef, McpResourceDef, McpResourceTemplateDef, McpToolDef,
};

/// Normalized MCP server capability manifest.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpManifest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub protocol_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<McpToolDef>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub resources: Vec<McpResourceDef>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub resource_templates: Vec<McpResourceTemplateDef>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub prompts: Vec<McpPromptDef>,
}

impl McpManifest {
    /// Parse an MCP manifest from a JSON or YAML string.
    pub fn parse_str(content: &str) -> crate::Result<Self> {
        let trimmed = content.trim();
        let value: Value = if trimmed.starts_with('{') || trimmed.starts_with('[') {
            serde_json::from_str(trimmed)
                .map_err(|e| crate::mp_err!("Invalid MCP JSON manifest: {e}"))?
        } else {
            serde_yaml_ng::from_str(trimmed)
                .map_err(|e| crate::mp_err!("Invalid MCP YAML manifest: {e}"))?
        };
        Self::from_value(&value)
    }

    /// Normalize any of the 3 supported manifest shapes into [`McpManifest`].
    pub fn from_value(value: &Value) -> crate::Result<Self> {
        // Shape 3b: bare array of tool definitions
        if let Some(arr) = value.as_array() {
            let tools: Vec<McpToolDef> = arr
                .iter()
                .map(|v| {
                    serde_json::from_value(v.clone())
                        .map_err(|e| crate::mp_err!("Invalid MCP tool entry in manifest: {e}"))
                })
                .collect::<crate::Result<_>>()?;
            return Ok(Self {
                tools,
                ..Self::default()
            });
        }

        let Some(root) = value.as_object() else {
            return Err(crate::mp_err!(
                "MCP manifest must be a JSON/YAML object or tool array"
            ));
        };

        // Official MCP Registry `server.json` sometimes wraps metadata inside `{ "server": { ... } }`
        let effective = root
            .get("server")
            .and_then(Value::as_object)
            .unwrap_or(root);

        let server_info = effective
            .get("serverInfo")
            .or_else(|| effective.get("server_info"))
            .and_then(Value::as_object);

        let server_name = server_info
            .and_then(|si| si.get("name"))
            .or_else(|| effective.get("serverName"))
            .or_else(|| effective.get("server_name"))
            .or_else(|| effective.get("name"))
            .and_then(Value::as_str)
            .map(str::to_string);

        let server_version = server_info
            .and_then(|si| si.get("version"))
            .or_else(|| effective.get("serverVersion"))
            .or_else(|| effective.get("server_version"))
            .or_else(|| effective.get("version"))
            .and_then(Value::as_str)
            .map(str::to_string);

        let protocol_version = effective
            .get("protocolVersion")
            .or_else(|| effective.get("protocol_version"))
            .and_then(Value::as_str)
            .map(str::to_string);

        let instructions = effective
            .get("instructions")
            .or_else(|| effective.get("description"))
            .and_then(Value::as_str)
            .map(str::to_string);

        let tools = parse_vec_field(effective, root, &["tools"], "tool")?;
        let resources = parse_vec_field(effective, root, &["resources"], "resource")?;
        let resource_templates = parse_vec_field(
            effective,
            root,
            &["resourceTemplates", "resource_templates"],
            "resource template",
        )?;
        let prompts = parse_vec_field(effective, root, &["prompts"], "prompt")?;

        // Recognize valid MCP Registry `server.json` documents even when they carry
        // `packages`/`remotes` without inline tools yet.
        let looks_like_manifest = !tools.is_empty()
            || !resources.is_empty()
            || !resource_templates.is_empty()
            || !prompts.is_empty()
            || server_info.is_some()
            || effective.contains_key("packages")
            || effective.contains_key("remotes")
            || root.contains_key("tools")
            || root.contains_key("resources")
            || root.contains_key("prompts");

        if !looks_like_manifest {
            return Err(crate::mp_err!(
                "Unrecognized MCP manifest shape: expected tools/resources/prompts, serverInfo, or MCP Registry server.json"
            ));
        }

        Ok(Self {
            server_name,
            server_version,
            protocol_version,
            instructions,
            tools,
            resources,
            resource_templates,
            prompts,
        })
    }
}

fn parse_vec_field<T: for<'de> Deserialize<'de>>(
    primary: &serde_json::Map<String, Value>,
    fallback: &serde_json::Map<String, Value>,
    keys: &[&str],
    label: &str,
) -> crate::Result<Vec<T>> {
    for key in keys {
        if let Some(val) = primary.get(*key).or_else(|| fallback.get(*key)) {
            let Some(arr) = val.as_array() else {
                return Err(crate::mp_err!("MCP manifest '{key}' must be an array"));
            };
            return arr
                .iter()
                .map(|item| {
                    serde_json::from_value(item.clone())
                        .map_err(|e| crate::mp_err!("Invalid MCP {label} in manifest: {e}"))
                })
                .collect();
        }
    }
    Ok(Vec::new())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn parses_all_three_manifest_shapes() {
        // 1. Introspection snapshot
        let snap = r#"{
            "protocolVersion": "2025-11-25",
            "serverInfo": { "name": "ops-mcp", "version": "1.2.3" },
            "tools": [{ "name": "deploy", "inputSchema": { "type": "object" } }],
            "resources": [{ "uri": "config://app", "name": "App Config" }],
            "resourceTemplates": [{ "uriTemplate": "logs://svc/{name}", "name": "Logs" }],
            "prompts": [{ "name": "brief", "arguments": [{ "name": "svc", "required": true }] }]
        }"#;
        let m1 = McpManifest::parse_str(snap).unwrap();
        assert_eq!(m1.server_name.as_deref(), Some("ops-mcp"));
        assert_eq!(m1.tools.len(), 1);
        assert_eq!(m1.resources.len(), 1);
        assert_eq!(m1.resource_templates.len(), 1);
        assert_eq!(m1.prompts.len(), 1);

        // 2. Official MCP Registry `server.json`
        let reg = r#"{
            "name": "io.github.example/ops-server",
            "version": "0.5.0",
            "description": "Ops MCP server",
            "remotes": [{ "type": "streamable-http", "url": "https://mcp.ops.test/mcp" }]
        }"#;
        let m2 = McpManifest::parse_str(reg).unwrap();
        assert_eq!(
            m2.server_name.as_deref(),
            Some("io.github.example/ops-server")
        );
        assert_eq!(m2.server_version.as_deref(), Some("0.5.0"));

        // 3. Tool-list-only
        let list = r#"{ "tools": [{ "name": "ping_host", "description": "Ping" }] }"#;
        let m3 = McpManifest::parse_str(list).unwrap();
        assert_eq!(m3.tools.len(), 1);
        assert_eq!(m3.tools.first().map(|t| t.name.as_str()), Some("ping_host"));
    }
}
