//! OpenAPI -> MCP projection.
//!
//! Converts every operation in an [`OperationTable`] into an [`McpToolDef`]
//! with:
//! - `name`: `snake_case(operationId)` (deduplicated)
//! - `title`: OpenAPI `summary`
//! - `description`: OpenAPI `description` / `summary` / `METHOD /path`
//! - `inputSchema`: merged path + query parameters + `requestBody` properties
//!   preserving JSON Schema validation keywords
//! - `outputSchema`: 2xx JSON response schema (wrapping top-level arrays in an
//!   object envelope `{ "items": [...] }` per MCP `2025-11-25`)
//! - `annotations`: `readOnlyHint`, `destructiveHint`, `idempotentHint`,
//!   `openWorldHint`

use http::Method;
use lean_string::LeanString;
use rustc_hash::FxHashSet;
use serde_json::{Map as JsonMap, Value as JsonValue, json};

use crate::mcp::DEFAULT_PROTOCOL_VERSION;
use crate::mcp::manifest::McpManifest;
use crate::mcp::protocol::{McpToolAnnotations, McpToolDef};
use crate::spec::infer::mcp::entities::to_snake_case;
use crate::spec::infer::openapi::document::{
    AdditionalProperties, JsonType, Operation, OperationTable, ParamIn, SchemaBook, SchemaKind,
    SchemaNode, SchemaRef, ValidationRules,
};
use crate::spec::validate::ValidationDirection;

const MAX_SCHEMA_DEPTH: usize = 8;

/// Mapping metadata kept alongside a projected tool so `McpBackend::from_openapi`
/// can bind directly to the original OpenAPI operation and shared `World`.
#[derive(Debug, Clone)]
pub struct ProjectedTool {
    pub operation_index: usize,
    pub tool_name: String,
    /// True when the OpenAPI 2xx response was a bare array and was wrapped in
    /// `{ "items": [...] }` for MCP `outputSchema` / `structuredContent`.
    pub wrapped_list_output: bool,
    pub path_params: Vec<LeanString>,
    pub query_params: Vec<LeanString>,
}

/// Project every OpenAPI operation into an [`McpManifest`].
#[must_use]
pub fn project_openapi_to_mcp(table: &OperationTable) -> McpManifest {
    project_openapi_with_ops(table).0
}

/// Project an [`OperationTable`] into an [`McpManifest`] plus per-tool binding
/// metadata referencing `table.operations`.
#[must_use]
pub fn project_openapi_with_ops(table: &OperationTable) -> (McpManifest, Vec<ProjectedTool>) {
    let mut tools = Vec::with_capacity(table.operations.len());
    let mut projected = Vec::with_capacity(table.operations.len());
    let mut used_names: FxHashSet<String> = FxHashSet::default();

    for (idx, op) in table.operations.iter().enumerate() {
        let base_name = {
            let s = to_snake_case(op.id.as_str());
            if s.is_empty() {
                format!("operation_{idx}")
            } else {
                s
            }
        };
        let tool_name = deduplicate_name(&base_name, &mut used_names);

        let (input_schema, path_params, query_params) = build_input_schema(&table.schemas, op);
        let (output_schema, wrapped_list_output) = build_output_schema(&table.schemas, op);

        let title = op.summary.as_ref().map(ToString::to_string);
        let description = op
            .description
            .as_ref()
            .or(op.summary.as_ref())
            .map(ToString::to_string)
            .or_else(|| Some(format!("{} {}", op.method, op.path)));

        let annotations = McpToolAnnotations {
            title: title.clone(),
            read_only_hint: Some(matches!(
                op.method,
                Method::GET | Method::HEAD | Method::OPTIONS
            )),
            destructive_hint: Some(op.method == Method::DELETE),
            idempotent_hint: Some(matches!(
                op.method,
                Method::GET | Method::HEAD | Method::OPTIONS | Method::PUT | Method::DELETE
            )),
            open_world_hint: Some(false),
        };

        tools.push(McpToolDef {
            name: tool_name.clone(),
            title,
            description,
            input_schema,
            output_schema,
            annotations: Some(annotations),
            execution: None,
        });

        projected.push(ProjectedTool {
            operation_index: idx,
            tool_name,
            wrapped_list_output,
            path_params,
            query_params,
        });
    }

    let server_name = if table.title.is_empty() || table.title.as_str() == "(untitled)" {
        "ferrimock-mcp".to_string()
    } else {
        table.title.to_string()
    };

    let manifest = McpManifest {
        server_name: Some(server_name),
        server_version: Some("1.0.0".to_string()),
        protocol_version: Some(DEFAULT_PROTOCOL_VERSION.to_string()),
        instructions: Some(format!(
            "MCP tools projected from OpenAPI specification '{}'",
            table.title
        )),
        tools,
        resources: Vec::new(),
        resource_templates: Vec::new(),
        prompts: Vec::new(),
    };

    (manifest, projected)
}

fn deduplicate_name(base: &str, used: &mut FxHashSet<String>) -> String {
    if used.insert(base.to_string()) {
        return base.to_string();
    }
    let mut suffix = 2u32;
    loop {
        let candidate = format!("{base}_{suffix}");
        if used.insert(candidate.clone()) {
            return candidate;
        }
        suffix = suffix.saturating_add(1);
    }
}

fn build_input_schema(
    book: &SchemaBook,
    op: &Operation,
) -> (JsonValue, Vec<LeanString>, Vec<LeanString>) {
    let mut properties = JsonMap::new();
    let mut required: Vec<String> = Vec::new();
    let mut path_params = Vec::new();
    let mut query_params = Vec::new();

    // 1. Path and query parameters
    for param in &op.parameters {
        match param.location {
            ParamIn::Path => path_params.push(param.name.clone()),
            ParamIn::Query => query_params.push(param.name.clone()),
            ParamIn::Header | ParamIn::Cookie => continue,
        }

        let mut prop_schema = param.schema.as_ref().map_or_else(
            || json!({ "type": "string" }),
            |s| schema_ref_to_json(book, s, ValidationDirection::Request, 0, &mut Vec::new()),
        );
        if let Some(ref desc) = param.description
            && let Some(map) = prop_schema.as_object_mut()
        {
            map.entry("description".to_string())
                .or_insert_with(|| JsonValue::String(desc.to_string()));
        }

        properties.insert(param.name.to_string(), prop_schema);
        if param.required || param.location == ParamIn::Path {
            push_unique(&mut required, param.name.as_str());
        }
    }

    // Ensure every path segment parameter is present even if omitted from `parameters:`.
    for param_name in op.path_params() {
        if !path_params.iter().any(|p| p == param_name) {
            path_params.push(param_name.clone());
        }
        properties
            .entry(param_name.to_string())
            .or_insert_with(|| json!({ "type": "string" }));
        push_unique(&mut required, param_name.as_str());
    }

    // 2. Request body schema
    let mut additional_properties: Option<JsonValue> = None;
    if let Some(ref body_ref) = op.request_body {
        let body_json = schema_ref_to_json(
            book,
            body_ref,
            ValidationDirection::Request,
            0,
            &mut Vec::new(),
        );
        if let Some(body_obj) = body_json.as_object()
            && let Some(body_props) = body_obj.get("properties").and_then(JsonValue::as_object)
        {
            let body_required: FxHashSet<&str> = body_obj
                .get("required")
                .and_then(JsonValue::as_array)
                .map_or_default(|arr| arr.iter().filter_map(JsonValue::as_str).collect());

            for (name, prop_val) in body_props {
                let is_read_only = prop_val
                    .get("readOnly")
                    .and_then(JsonValue::as_bool)
                    .unwrap_or(false);
                properties
                    .entry(name.clone())
                    .or_insert_with(|| prop_val.clone());
                if body_required.contains(name.as_str()) && !is_read_only {
                    push_unique(&mut required, name.as_str());
                }
            }
            if let Some(addl) = body_obj.get("additionalProperties") {
                additional_properties = Some(addl.clone());
            }
        } else {
            properties.insert("body".to_string(), body_json);
            if op.request_body_required {
                push_unique(&mut required, "body");
            }
        }
    }

    let mut root = JsonMap::new();
    root.insert("type".to_string(), JsonValue::String("object".to_string()));
    root.insert("properties".to_string(), JsonValue::Object(properties));
    if !required.is_empty() {
        root.insert(
            "required".to_string(),
            JsonValue::Array(required.into_iter().map(JsonValue::String).collect()),
        );
    }
    if let Some(addl) = additional_properties {
        root.insert("additionalProperties".to_string(), addl);
    }

    (JsonValue::Object(root), path_params, query_params)
}

fn build_output_schema(book: &SchemaBook, op: &Operation) -> (Option<JsonValue>, bool) {
    let Some(schema_ref) = op.success().and_then(|resp| resp.schema.as_ref()) else {
        return (None, false);
    };

    let raw = schema_ref_to_json(
        book,
        schema_ref,
        ValidationDirection::Response,
        0,
        &mut Vec::new(),
    );

    let is_object = raw.get("type").and_then(JsonValue::as_str) == Some("object")
        || raw.get("properties").is_some();

    if is_object {
        return (Some(raw), false);
    }

    // MCP 2025-11-25 requires `outputSchema` / `structuredContent` to be a JSON object.
    let is_array = raw.get("type").and_then(JsonValue::as_str) == Some("array")
        || raw.get("items").is_some();
    if is_array {
        let wrapped = json!({
            "type": "object",
            "required": ["items"],
            "properties": {
                "items": raw,
                "total": { "type": "integer" }
            }
        });
        return (Some(wrapped), true);
    }

    let wrapped = json!({
        "type": "object",
        "required": ["value"],
        "properties": {
            "value": raw
        }
    });
    (Some(wrapped), false)
}

/// Convert an OpenAPI [`SchemaRef`] into a self-contained JSON Schema `Value`
/// with local `$ref`s inlined (cycle-guarded).
fn schema_ref_to_json(
    book: &SchemaBook,
    reference: &SchemaRef,
    direction: ValidationDirection,
    depth: usize,
    seen: &mut Vec<LeanString>,
) -> JsonValue {
    if depth >= MAX_SCHEMA_DEPTH {
        return json!({});
    }
    match reference {
        SchemaRef::Named(name) => {
            if seen.iter().any(|s| s == name) {
                return json!({ "type": "object" });
            }
            let Some(node) = book.effective(reference) else {
                return json!({});
            };
            seen.push(name.clone());
            let mut val = schema_node_to_json(book, &node, direction, depth + 1, seen);
            if let Some(map) = val.as_object_mut() {
                map.entry("title".to_string())
                    .or_insert_with(|| JsonValue::String(name.to_string()));
            }
            seen.pop();
            val
        }
        SchemaRef::Inline(node) => {
            if !node.all_of.is_empty()
                && let Some(effective) = book.effective(reference)
            {
                return schema_node_to_json(book, &effective, direction, depth + 1, seen);
            }
            schema_node_to_json(book, node, direction, depth + 1, seen)
        }
    }
}

fn schema_node_to_json(
    book: &SchemaBook,
    node: &SchemaNode,
    direction: ValidationDirection,
    depth: usize,
    seen: &mut Vec<LeanString>,
) -> JsonValue {
    let mut map = JsonMap::new();
    let rules = node.validation.as_deref();

    // Type
    write_type(&mut map, node, rules);

    if let Some(ref title) = node.title {
        map.insert("title".to_string(), JsonValue::String(title.to_string()));
    }
    if let Some(ref desc) = node.description {
        map.insert(
            "description".to_string(),
            JsonValue::String(desc.to_string()),
        );
    }
    if let Some(ref fmt) = node.format {
        map.insert("format".to_string(), JsonValue::String(fmt.to_string()));
    }

    // Properties & required
    if !node.properties.is_empty() {
        let mut props = JsonMap::new();
        let mut req = Vec::new();
        for prop in &node.properties {
            let prop_val = schema_ref_to_json(book, &prop.schema, direction, depth + 1, seen);
            let is_read_only = prop_val
                .get("readOnly")
                .and_then(JsonValue::as_bool)
                .unwrap_or(false);
            let is_write_only = prop_val
                .get("writeOnly")
                .and_then(JsonValue::as_bool)
                .unwrap_or(false);
            props.insert(prop.name.to_string(), prop_val);
            if prop.required {
                let skip_req = (direction == ValidationDirection::Request && is_read_only)
                    || (direction == ValidationDirection::Response && is_write_only);
                if !skip_req {
                    push_unique(&mut req, prop.name.as_str());
                }
            }
        }
        map.insert("properties".to_string(), JsonValue::Object(props));
        if !req.is_empty() {
            map.insert(
                "required".to_string(),
                JsonValue::Array(req.into_iter().map(JsonValue::String).collect()),
            );
        }
    }

    // Array items
    if let Some(ref items) = node.items {
        map.insert(
            "items".to_string(),
            schema_ref_to_json(book, items, direction, depth + 1, seen),
        );
    }

    // Constraints from SchemaNode
    if let Some(min_len) = node.constraints.min_length {
        map.insert("minLength".to_string(), json!(min_len));
    }
    if let Some(max_len) = node.constraints.max_length {
        map.insert("maxLength".to_string(), json!(max_len));
    }
    if let Some(ref pat) = node.constraints.pattern {
        map.insert("pattern".to_string(), JsonValue::String(pat.to_string()));
    }

    // Validation rules (numeric, array, object, enum, const, composition, access flags)
    if let Some(rules) = rules {
        write_validation_rules(&mut map, book, rules, direction, depth, seen);
    } else if !node.enum_values.is_empty() {
        map.insert(
            "enum".to_string(),
            JsonValue::Array(
                node.enum_values
                    .iter()
                    .map(|s| JsonValue::String(s.to_string()))
                    .collect(),
            ),
        );
    }

    JsonValue::Object(map)
}

fn write_type(
    map: &mut JsonMap<String, JsonValue>,
    node: &SchemaNode,
    rules: Option<&ValidationRules>,
) {
    if let Some(rules) = rules
        && !rules.types.is_empty()
    {
        let mut type_names: Vec<String> = rules.types.iter().map(ToString::to_string).collect();
        if node.nullable && !type_names.iter().any(|t| t == "null") {
            type_names.push("null".to_string());
        }
        if type_names.len() == 1
            && let Some(only) = type_names.first()
        {
            map.insert("type".to_string(), JsonValue::String(only.clone()));
        } else {
            map.insert(
                "type".to_string(),
                JsonValue::Array(type_names.into_iter().map(JsonValue::String).collect()),
            );
        }
        return;
    }

    let kind_str = match node.effective_kind() {
        SchemaKind::Object => Some("object"),
        SchemaKind::Array => Some("array"),
        SchemaKind::String => Some("string"),
        SchemaKind::Integer => Some("integer"),
        SchemaKind::Number => Some("number"),
        SchemaKind::Boolean => Some("boolean"),
        SchemaKind::Any => None,
    };

    if let Some(t) = kind_str {
        if node.nullable {
            map.insert("type".to_string(), json!([t, "null"]));
        } else {
            map.insert("type".to_string(), JsonValue::String(t.to_string()));
        }
    }
}

fn write_validation_rules(
    map: &mut JsonMap<String, JsonValue>,
    book: &SchemaBook,
    rules: &ValidationRules,
    direction: ValidationDirection,
    depth: usize,
    seen: &mut Vec<LeanString>,
) {
    if let Some(min) = rules.minimum {
        map.insert("minimum".to_string(), json!(min));
    }
    if let Some(ex_min) = rules.exclusive_minimum {
        map.insert("exclusiveMinimum".to_string(), json!(ex_min));
    }
    if let Some(max) = rules.maximum {
        map.insert("maximum".to_string(), json!(max));
    }
    if let Some(ex_max) = rules.exclusive_maximum {
        map.insert("exclusiveMaximum".to_string(), json!(ex_max));
    }
    if let Some(mult) = rules.multiple_of {
        map.insert("multipleOf".to_string(), json!(mult));
    }
    if let Some(ref pat) = rules.pattern {
        map.entry("pattern".to_string())
            .or_insert_with(|| JsonValue::String(pat.to_string()));
    }
    if let Some(min_i) = rules.min_items {
        map.insert("minItems".to_string(), json!(min_i));
    }
    if let Some(max_i) = rules.max_items {
        map.insert("maxItems".to_string(), json!(max_i));
    }
    if rules.unique_items {
        map.insert("uniqueItems".to_string(), JsonValue::Bool(true));
    }
    if let Some(min_p) = rules.min_properties {
        map.insert("minProperties".to_string(), json!(min_p));
    }
    if let Some(max_p) = rules.max_properties {
        map.insert("maxProperties".to_string(), json!(max_p));
    }
    if let Some(ref addl) = rules.additional_properties {
        let val = match addl {
            AdditionalProperties::Bool(b) => JsonValue::Bool(*b),
            AdditionalProperties::Schema(s) => {
                schema_ref_to_json(book, s, direction, depth + 1, seen)
            }
        };
        map.insert("additionalProperties".to_string(), val);
    }
    if let Some(ref enum_vals) = rules.enum_values {
        map.insert("enum".to_string(), JsonValue::Array(enum_vals.clone()));
    }
    if let Some(ref const_val) = rules.const_value {
        map.insert("const".to_string(), const_val.clone());
    }
    if !rules.one_of.is_empty() {
        let branches: Vec<JsonValue> = rules
            .one_of
            .iter()
            .map(|r| schema_ref_to_json(book, r, direction, depth + 1, seen))
            .collect();
        map.insert("oneOf".to_string(), JsonValue::Array(branches));
    }
    if !rules.any_of.is_empty() {
        let branches: Vec<JsonValue> = rules
            .any_of
            .iter()
            .map(|r| schema_ref_to_json(book, r, direction, depth + 1, seen))
            .collect();
        map.insert("anyOf".to_string(), JsonValue::Array(branches));
    }
    if let Some(ref not_ref) = rules.not {
        map.insert(
            "not".to_string(),
            schema_ref_to_json(book, not_ref, direction, depth + 1, seen),
        );
    }
    if rules.read_only {
        map.insert("readOnly".to_string(), JsonValue::Bool(true));
    }
    if rules.write_only {
        map.insert("writeOnly".to_string(), JsonValue::Bool(true));
    }
    // Preserve required names absent from `properties` if any
    if !rules.required.is_empty() && !map.contains_key("properties") {
        let reqs: Vec<JsonValue> = rules
            .required
            .iter()
            .map(|r| JsonValue::String(r.to_string()))
            .collect();
        map.insert("required".to_string(), JsonValue::Array(reqs));
    }

    // Keep unused JsonType import clean if needed
    let _ = std::mem::size_of::<JsonType>();
}

fn push_unique(list: &mut Vec<String>, item: &str) {
    if !list.iter().any(|existing| existing == item) {
        list.push(item.to_string());
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]
mod tests {
    use super::*;
    use crate::spec::infer::openapi::parse_openapi;

    const SHOP: &str = r#"
openapi: 3.0.3
info:
  title: Shop API
paths:
  /v1/orders:
    get:
      operationId: listOrders
      summary: List orders
      parameters:
        - name: limit
          in: query
          schema: { type: integer, minimum: 1, maximum: 100 }
      responses:
        "200":
          content:
            application/json:
              schema:
                type: array
                items: { $ref: '#/components/schemas/Order' }
    post:
      operationId: createOrder
      summary: Create an order
      requestBody:
        required: true
        content:
          application/json:
            schema: { $ref: '#/components/schemas/Order' }
      responses:
        "201":
          content:
            application/json:
              schema: { $ref: '#/components/schemas/Order' }
  /v1/orders/{order_id}:
    parameters:
      - name: order_id
        in: path
        required: true
        schema: { type: string }
    get:
      operationId: getOrder
      summary: Get an order
      responses:
        "200":
          content:
            application/json:
              schema: { $ref: '#/components/schemas/Order' }
    delete:
      operationId: deleteOrder
      summary: Delete an order
      responses:
        "204": { description: deleted }
components:
  schemas:
    Order:
      type: object
      required: [id, item, quantity]
      properties:
        id: { type: string, readOnly: true }
        item: { type: string }
        quantity: { type: integer, minimum: 1 }
"#;

    #[test]
    fn projects_openapi_operations_to_mcp_tools() {
        let (table, _) = parse_openapi(SHOP).unwrap();
        let manifest = project_openapi_to_mcp(&table);
        assert_eq!(manifest.server_name.as_deref(), Some("Shop API"));
        assert_eq!(manifest.tools.len(), 4);

        let create = manifest
            .tools
            .iter()
            .find(|t| t.name == "create_order")
            .unwrap();
        assert_eq!(create.title.as_deref(), Some("Create an order"));
        let reqs = create.input_schema["required"].as_array().unwrap();
        assert!(reqs.contains(&json!("item")));
        assert!(reqs.contains(&json!("quantity")));
        assert!(
            !reqs.contains(&json!("id")),
            "readOnly id must not be required in create_order inputSchema"
        );
        assert_eq!(
            create.input_schema["properties"]["quantity"]["minimum"],
            json!(1.0)
        );
        assert_eq!(
            create.annotations.as_ref().unwrap().read_only_hint,
            Some(false)
        );

        let del = manifest
            .tools
            .iter()
            .find(|t| t.name == "delete_order")
            .unwrap();
        assert_eq!(
            del.annotations.as_ref().unwrap().destructive_hint,
            Some(true)
        );
        assert_eq!(
            del.annotations.as_ref().unwrap().idempotent_hint,
            Some(true)
        );

        let list = manifest
            .tools
            .iter()
            .find(|t| t.name == "list_orders")
            .unwrap();
        assert_eq!(
            list.annotations.as_ref().unwrap().read_only_hint,
            Some(true)
        );
        assert_eq!(
            list.output_schema.as_ref().unwrap()["type"],
            json!("object"),
            "top-level array response is wrapped in an object outputSchema"
        );
    }
}
