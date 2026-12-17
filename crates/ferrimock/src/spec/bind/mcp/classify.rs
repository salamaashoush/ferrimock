//! Classifying MCP tools onto the shared [`EntityGraph`] (`RootPlan`).
//!
//! Recognizes CRUD-shaped tools (`create_*`, `get_*`, `list_*`, `update_*`,
//! `delete_*`, `me`/`viewer`/`current_user`) and resolves target entities,
//! key arguments, input wrappers, and response payload wrappers.

use lean_string::LeanString;
use serde_json::Value as JsonValue;

use crate::core::world::model::EntityGraph;
use crate::mcp::protocol::McpToolDef;
use crate::spec::bind::plan::RootPlan;
use crate::spec::infer::mcp::entities::{
    CrudVerb, collect_defs, parse_tool_crud, resolve_ref, singularize, to_pascal_case,
    to_snake_case,
};

/// Classify an [`McpToolDef`] against the merged [`EntityGraph`].
#[must_use]
pub fn classify_tool(tool: &McpToolDef, graph: &EntityGraph) -> RootPlan {
    let parsed_crud = parse_tool_crud(&tool.name);
    let output_hint = tool
        .output_schema
        .as_ref()
        .and_then(|s| output_entity_hint(s, graph));

    let Some((verb, noun)) = parsed_crud else {
        return RootPlan::Unclassified;
    };

    // Resolve the target entity: prefer output_schema match if it agrees or is unambiguous,
    // otherwise match the noun extracted from the tool name against the entity graph.
    let entity = find_entity_by_noun(&noun, graph)
        .or_else(|| output_hint.as_ref().map(|h| h.entity.clone()));

    let Some(entity) = entity else {
        return RootPlan::Unclassified;
    };

    // Respect explicit MCP behavioral annotations when they clearly contradict a guess.
    if let Some(ref ann) = tool.annotations
        && ann.read_only_hint == Some(true)
        && matches!(verb, CrudVerb::Create | CrudVerb::Update | CrudVerb::Delete)
    {
        return RootPlan::Unclassified;
    }

    let payload_field = output_hint
        .as_ref()
        .filter(|h| h.entity == entity)
        .and_then(|h| h.payload_field.clone());

    let key_arg = detect_key_arg(tool, &entity, graph);
    let input_arg = detect_input_wrapper(tool);

    match verb {
        CrudVerb::Viewer => RootPlan::Viewer {
            entity,
            members: Vec::new(),
        },
        CrudVerb::List => RootPlan::List {
            entity,
            members: Vec::new(),
            connection: None,
            payload_field,
        },
        CrudVerb::Get => {
            if output_hint.as_ref().is_some_and(|h| h.is_list) {
                return RootPlan::List {
                    entity,
                    members: Vec::new(),
                    connection: None,
                    payload_field,
                };
            }
            RootPlan::Get {
                entity,
                members: Vec::new(),
                key_arg,
            }
        }
        CrudVerb::Create => RootPlan::Create {
            entity,
            input_arg,
            payload_field,
        },
        CrudVerb::Update => RootPlan::Update {
            entity,
            key_arg,
            input_arg,
            payload_field,
        },
        CrudVerb::Delete => RootPlan::Delete {
            entity,
            key_arg,
            payload_field,
        },
    }
}

struct OutputHint {
    entity: LeanString,
    is_list: bool,
    payload_field: Option<LeanString>,
}

fn find_entity_by_noun(noun: &str, graph: &EntityGraph) -> Option<LeanString> {
    let exact = to_pascal_case(noun);
    if let Some(found) = graph
        .entities()
        .find(|e| e.name.eq_ignore_ascii_case(&exact))
    {
        return Some(found.name.clone());
    }
    let sing = to_pascal_case(&singularize(noun));
    graph
        .entities()
        .find(|e| e.name.eq_ignore_ascii_case(&sing))
        .map(|e| e.name.clone())
}

fn output_entity_hint(schema: &JsonValue, graph: &EntityGraph) -> Option<OutputHint> {
    let defs = collect_defs(schema);
    let (resolved, ref_name) = resolve_ref(schema, &defs, 0);
    let obj = resolved.as_object()?;

    // Direct entity object
    if let Some(entity) = match_schema_to_entity(resolved, ref_name, graph) {
        return Some(OutputHint {
            entity,
            is_list: false,
            payload_field: None,
        });
    }

    // Direct array of entity objects
    if let Some(items) = obj.get("items") {
        let (item_schema, item_ref) = resolve_ref(items, &defs, 0);
        if let Some(entity) = match_schema_to_entity(item_schema, item_ref, graph) {
            return Some(OutputHint {
                entity,
                is_list: true,
                payload_field: None,
            });
        }
    }

    // Wrapped envelope: `{ "items": [Entity], ... }` or `{ "user": Entity }`
    let props = obj.get("properties").and_then(JsonValue::as_object)?;
    for (prop_name, prop_schema) in props {
        let (p_res, p_ref) = resolve_ref(prop_schema, &defs, 0);
        let Some(p_obj) = p_res.as_object() else {
            continue;
        };
        if let Some(items) = p_obj.get("items") {
            let (item_schema, item_ref) = resolve_ref(items, &defs, 0);
            if let Some(entity) = match_schema_to_entity(item_schema, item_ref, graph)
                .or_else(|| find_entity_by_noun(prop_name, graph))
            {
                return Some(OutputHint {
                    entity,
                    is_list: true,
                    payload_field: Some(LeanString::from(prop_name.as_str())),
                });
            }
        }
        if let Some(entity) = match_schema_to_entity(p_res, p_ref, graph)
            .or_else(|| {
                p_obj
                    .contains_key("properties")
                    .then(|| find_entity_by_noun(prop_name, graph))
                    .flatten()
            })
        {
            return Some(OutputHint {
                entity,
                is_list: false,
                payload_field: Some(LeanString::from(prop_name.as_str())),
            });
        }
    }

    None
}

fn match_schema_to_entity(
    schema: &JsonValue,
    ref_name: Option<&str>,
    graph: &EntityGraph,
) -> Option<LeanString> {
    if let Some(title) = schema.get("title").and_then(JsonValue::as_str)
        && let Some(e) = find_entity_by_noun(title, graph)
    {
        return Some(e);
    }
    if let Some(r) = ref_name
        && let Some(e) = find_entity_by_noun(r, graph)
    {
        return Some(e);
    }
    None
}

fn detect_key_arg(tool: &McpToolDef, entity: &str, graph: &EntityGraph) -> LeanString {
    let entity_key = graph
        .get(entity)
        .and_then(|e| e.key.as_single())
        .map_or("id", LeanString::as_str);

    let Some(props) = tool
        .input_schema
        .get("properties")
        .and_then(JsonValue::as_object)
    else {
        return LeanString::from(entity_key);
    };

    // 1. Exact `<entity>_id` (e.g. `order_id`)
    let entity_id_snake = format!("{}_id", to_snake_case(entity));
    if props.contains_key(&entity_id_snake) {
        return LeanString::from(entity_id_snake.as_str());
    }

    // 2. Entity's primary key field name (usually `id`)
    if props.contains_key(entity_key) {
        return LeanString::from(entity_key);
    }

    // 3. Generic `id` or `uuid`
    for fallback in ["id", "uuid", "key"] {
        if props.contains_key(fallback) {
            return LeanString::from(fallback);
        }
    }

    // 4. Any `*_id` property
    if let Some(id_key) = props.keys().find(|k| k.ends_with("_id") || k.ends_with("Id")) {
        return LeanString::from(id_key.as_str());
    }

    // 5. Single required argument
    if let Some(req) = tool
        .input_schema
        .get("required")
        .and_then(JsonValue::as_array)
        && req.len() == 1
        && let Some(only) = req.first().and_then(JsonValue::as_str)
    {
        return LeanString::from(only);
    }

    LeanString::from(entity_key)
}

fn detect_input_wrapper(tool: &McpToolDef) -> Option<LeanString> {
    let props = tool
        .input_schema
        .get("properties")
        .and_then(JsonValue::as_object)?;
    for candidate in ["input", "data", "payload", "body"] {
        if let Some(sub) = props.get(candidate)
            && (sub.get("type").and_then(JsonValue::as_str) == Some("object")
                || sub.get("properties").is_some())
        {
            return Some(LeanString::from(candidate));
        }
    }
    None
}
