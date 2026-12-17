//! Executing MCP `prompts/get` with required-argument validation (`-32602`)
//! and deterministic message rendering.

use std::fmt::Write as _;

use serde_json::{Map as JsonMap, Value as JsonValue, json};

use crate::mcp::protocol::{ERR_INVALID_PARAMS, McpPromptDef, json_rpc_error, json_rpc_result};

/// One schema-declared MCP prompt ready to answer `prompts/get`.
pub struct BoundPrompt {
    pub def: McpPromptDef,
}

impl BoundPrompt {
    #[must_use]
    pub fn new(def: McpPromptDef) -> Self {
        Self { def }
    }

    /// Validate required prompt arguments (`-32602` if missing) and render
    /// prompt messages.
    #[must_use]
    pub fn get(&self, req_id: &JsonValue, params: &JsonValue) -> JsonValue {
        let args = params
            .get("arguments")
            .and_then(JsonValue::as_object);

        let missing: Vec<&str> = self
            .def
            .arguments
            .iter()
            .filter(|arg| arg.required)
            .filter(|arg| {
                args.and_then(|m| m.get(arg.name.as_str()))
                    .is_none_or(JsonValue::is_null)
            })
            .map(|arg| arg.name.as_str())
            .collect();

        if !missing.is_empty() {
            return json_rpc_error(
                req_id,
                ERR_INVALID_PARAMS,
                format!(
                    "Missing required argument(s) for prompt '{}': {}",
                    self.def.name,
                    missing.join(", ")
                ),
                Some(json!({
                    "prompt": self.def.name,
                    "missing": missing,
                })),
            );
        }

        let mut text = self
            .def
            .description
            .clone()
            .unwrap_or_else(|| format!("Prompt '{}'", self.def.name));

        if let Some(arg_map) = args
            && !arg_map.is_empty()
        {
            let mut keys: Vec<&String> = arg_map.keys().collect();
            keys.sort();
            text.push_str("\n\nArguments:");
            for key in keys {
                if let Some(val) = arg_map.get(key) {
                    let rendered = match val {
                        JsonValue::String(s) => s.clone(),
                        other => other.to_string(),
                    };
                    let _ = write!(text, "\n- {key}: {rendered}");
                }
            }
        }

        let mut result = JsonMap::new();
        if let Some(ref desc) = self.def.description {
            result.insert("description".to_string(), JsonValue::String(desc.clone()));
        }
        result.insert(
            "messages".to_string(),
            json!([{
                "role": "user",
                "content": {
                    "type": "text",
                    "text": text,
                }
            }]),
        );

        json_rpc_result(req_id, &JsonValue::Object(result))
    }
}
