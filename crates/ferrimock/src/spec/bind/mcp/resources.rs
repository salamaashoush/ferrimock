//! Executing MCP `resources/read` for static resources and RFC 6570 URI
//! templates (`users://{id}`, `logs://service/{name}`).
//!
//! When a resource template correlates with an entity in [`World`], reads query
//! live store state (returning JSON-RPC `-32002` if missing); otherwise renders
//! deterministic content incorporating template captures.

use std::sync::Arc;

use rustc_hash::FxHashMap;
use serde_json::{Map as JsonMap, Value as JsonValue, json};

use crate::core::{EntityQuery, World};
use crate::mcp::protocol::{
    ERR_RESOURCE_NOT_FOUND, McpResourceDef, McpResourceTemplateDef, json_rpc_error,
    json_rpc_result,
};
use crate::spec::infer::mcp::entities::{ResourceBinding, singularize, to_pascal_case};
use crate::types::McpPattern;

/// One static MCP resource bound to the shared [`World`].
pub struct BoundResource {
    pub def: McpResourceDef,
    pub world: Arc<World>,
}

impl BoundResource {
    #[must_use]
    pub fn new(def: McpResourceDef, world: Arc<World>) -> Self {
        Self { def, world }
    }

    /// Answer `resources/read` for this static resource.
    #[must_use]
    pub fn read(&self, req_id: &JsonValue, params: &JsonValue) -> JsonValue {
        let uri = params
            .get("uri")
            .and_then(JsonValue::as_str)
            .unwrap_or(self.def.uri.as_str());
        let mime = self
            .def
            .mime_type
            .as_deref()
            .unwrap_or("application/json");

        // If the resource URI scheme corresponds to a live entity in World, serve live records.
        let text = if let Some(entity_records) = self.try_live_collection_text(uri) {
            entity_records
        } else if mime.contains("json") {
            let payload = json!({
                "uri": uri,
                "name": self.def.name,
                "description": self.def.description,
                "seed": self.world.seed(),
            });
            serde_json::to_string_pretty(&payload).unwrap_or_else(|_| payload.to_string())
        } else {
            self.def
                .description
                .clone()
                .unwrap_or_else(|| format!("Resource {} ({uri})", self.def.name))
        };

        json_rpc_result(
            req_id,
            &json!({
                "contents": [{
                    "uri": uri,
                    "mimeType": mime,
                    "text": text,
                }]
            }),
        )
    }

    fn try_live_collection_text(&self, uri: &str) -> Option<String> {
        let (scheme, _) = uri.split_once("://")?;
        let candidate = to_pascal_case(&singularize(scheme));
        let graph = self.world.graph();
        let entity = graph
            .entities()
            .find(|e| e.name.eq_ignore_ascii_case(&candidate))?;
        let page = self
            .world
            .list(entity.name.as_str(), &EntityQuery::default())
            .ok()?;
        let payload = json!({
            "uri": uri,
            "entity": entity.name,
            "items": page.records,
            "total": page.total,
        });
        Some(serde_json::to_string_pretty(&payload).unwrap_or_else(|_| payload.to_string()))
    }
}

/// One RFC 6570 MCP resource template bound to the shared [`World`].
pub struct BoundResourceTemplate {
    pub def: McpResourceTemplateDef,
    pub pattern: McpPattern,
    pub entity_binding: Option<ResourceBinding>,
    pub world: Arc<World>,
}

impl BoundResourceTemplate {
    pub fn new(
        def: McpResourceTemplateDef,
        entity_binding: Option<ResourceBinding>,
        world: Arc<World>,
    ) -> crate::Result<Self> {
        let pattern = McpPattern::parse(&def.uri_template, true)?;
        Ok(Self {
            def,
            pattern,
            entity_binding,
            world,
        })
    }

    /// Answer `resources/read` for a URI matching this template.
    #[must_use]
    pub fn read(
        &self,
        req_id: &JsonValue,
        params: &JsonValue,
        existing_captures: &FxHashMap<String, String>,
    ) -> JsonValue {
        let uri = params
            .get("uri")
            .and_then(JsonValue::as_str)
            .unwrap_or("");

        let mut captures = existing_captures.clone();
        if captures.is_empty()
            && let Some(extracted) = self.pattern.extract_captures(uri)
        {
            captures.extend(extracted);
        }

        // Entity-backed resource template: query live World!
        if let Some(ref binding) = self.entity_binding {
            let key = captures
                .get(binding.key_param.as_str())
                .or_else(|| captures.values().next())
                .map(String::as_str);

            if let Some(key_str) = key {
                return match self.world.get(binding.entity.as_str(), key_str) {
                    Some(record) => {
                        let mime = self
                            .def
                            .mime_type
                            .as_deref()
                            .unwrap_or("application/json");
                        let text = serde_json::to_string_pretty(&record)
                            .unwrap_or_else(|_| record.to_string());
                        json_rpc_result(
                            req_id,
                            &json!({
                                "contents": [{
                                    "uri": uri,
                                    "mimeType": mime,
                                    "text": text,
                                }]
                            }),
                        )
                    }
                    None => json_rpc_error(
                        req_id,
                        ERR_RESOURCE_NOT_FOUND,
                        format!("{} '{}' not found for resource '{}'", binding.entity, key_str, uri),
                        Some(json!({ "uri": uri, "entity": binding.entity, "id": key_str })),
                    ),
                };
            }
        }

        // Non-entity template: deterministically render captures into content.
        let mime = self.def.mime_type.as_deref().unwrap_or("text/plain");
        let text = if mime.contains("json") {
            let mut caps_obj = JsonMap::new();
            let mut keys: Vec<&String> = captures.keys().collect();
            keys.sort();
            for k in keys {
                if let Some(v) = captures.get(k) {
                    caps_obj.insert(k.clone(), JsonValue::String(v.clone()));
                }
            }
            let payload = json!({
                "uri": uri,
                "template": self.def.uri_template,
                "name": self.def.name,
                "captures": JsonValue::Object(caps_obj),
            });
            serde_json::to_string_pretty(&payload).unwrap_or_else(|_| payload.to_string())
        } else {
            let mut pairs: Vec<String> = captures
                .iter()
                .map(|(k, v)| format!("{k}={v}"))
                .collect();
            pairs.sort();
            if pairs.is_empty() {
                format!("Resource {} ({uri})", self.def.name)
            } else {
                format!("{}: {} ({})", self.def.name, uri, pairs.join(", "))
            }
        };

        json_rpc_result(
            req_id,
            &json!({
                "contents": [{
                    "uri": uri,
                    "mimeType": mime,
                    "text": text,
                }]
            }),
        )
    }
}
