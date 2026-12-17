//! Inferring an [`EntityGraph`] from an [`McpManifest`].
//!
//! Walks tool `outputSchema` (and CRUD `inputSchema`s) to discover object
//! types with identity (`id`, `*_id`, `uuid`, `guid`), builds semantic
//! [`FieldDef`]s, links foreign keys, and correlates RFC 6570
//! `resourceTemplates` (`users://{id}`) with inferred entities.

use std::collections::BTreeMap;

use lean_string::LeanString;
use rustc_hash::FxHashSet;
use serde_json::{Map as JsonMap, Value as JsonValue};

use crate::core::world::model::{
    Cardinality, Carrier, CompositeKey, Confidence, Constraints, EntityGraph, EntityType, FieldDef,
    Provenance, Relation, Rule, Scalar, ScalarKind, ValueSpec,
};
use crate::mcp::manifest::McpManifest;
use crate::mcp::protocol::McpResourceTemplateDef;
use crate::spec::infer::semantics::{semantic_fits, semantic_of, text_shape_of};

const MAX_EMBED_DEPTH: usize = 4;
const MAX_REF_DEPTH: usize = 8;

/// Correlation between an MCP RFC 6570 `resourceTemplate` and a live `World` entity.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResourceBinding {
    pub uri_template: LeanString,
    pub entity: LeanString,
    pub key_param: LeanString,
}

/// Result of inferring an entity model from an [`McpManifest`].
#[derive(Debug, Clone, Default)]
pub struct McpInference {
    pub graph: EntityGraph,
    pub resource_bindings: Vec<ResourceBinding>,
}

/// CRUD verb recognized on MCP tool names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CrudVerb {
    Create,
    Get,
    List,
    Update,
    Delete,
    Viewer,
}

/// Parse a tool name into `(verb, entity_noun)`.
#[must_use]
pub(crate) fn parse_tool_crud(name: &str) -> Option<(CrudVerb, String)> {
    const PREFIXES: [(&str, CrudVerb); 25] = [
        ("create_", CrudVerb::Create),
        ("add_", CrudVerb::Create),
        ("new_", CrudVerb::Create),
        ("insert_", CrudVerb::Create),
        ("register_", CrudVerb::Create),
        ("list_", CrudVerb::List),
        ("search_", CrudVerb::List),
        ("query_", CrudVerb::List),
        ("all_", CrudVerb::List),
        ("browse_", CrudVerb::List),
        ("get_", CrudVerb::Get),
        ("fetch_", CrudVerb::Get),
        ("find_", CrudVerb::Get),
        ("read_", CrudVerb::Get),
        ("show_", CrudVerb::Get),
        ("lookup_", CrudVerb::Get),
        ("retrieve_", CrudVerb::Get),
        ("update_", CrudVerb::Update),
        ("edit_", CrudVerb::Update),
        ("patch_", CrudVerb::Update),
        ("modify_", CrudVerb::Update),
        ("replace_", CrudVerb::Update),
        ("delete_", CrudVerb::Delete),
        ("remove_", CrudVerb::Delete),
        ("destroy_", CrudVerb::Delete),
    ];

    let snake = to_snake_case(name);
    if matches!(
        snake.as_str(),
        "me" | "viewer" | "whoami" | "current_user" | "get_me" | "get_viewer" | "get_current_user"
    ) {
        return Some((CrudVerb::Viewer, "user".to_string()));
    }

    if let Some(rest) = snake.strip_prefix("get_all_")
        && !rest.is_empty()
    {
        return Some((CrudVerb::List, singularize(rest)));
    }

    for (prefix, verb) in PREFIXES {
        if let Some(rest) = snake.strip_prefix(prefix)
            && !rest.is_empty()
        {
            let noun = if matches!(verb, CrudVerb::List) {
                singularize(rest)
            } else {
                rest.to_string()
            };
            return Some((verb, noun));
        }
    }

    None
}

struct CandidateEntity {
    key_field: Option<LeanString>,
    fields: BTreeMap<String, FieldDef>,
    provenance_detail: LeanString,
    crud_verbs: FxHashSet<u8>,
}

impl CandidateEntity {
    fn new(detail: impl Into<LeanString>) -> Self {
        Self {
            key_field: None,
            fields: BTreeMap::new(),
            provenance_detail: detail.into(),
            crud_verbs: FxHashSet::default(),
        }
    }

    fn merge_fields(&mut self, incoming: Vec<FieldDef>) {
        for field in incoming {
            self.fields
                .entry(field.name.to_string())
                .or_insert(field);
        }
    }
}

/// Infer an [`EntityGraph`] and correlated resource template bindings from an
/// [`McpManifest`].
#[must_use]
pub fn to_entity_graph(manifest: &McpManifest) -> McpInference {
    let mut candidates: BTreeMap<String, CandidateEntity> = BTreeMap::new();

    // Pass 1: Walk tool outputSchemas and CRUD inputSchemas.
    for tool in &manifest.tools {
        let crud = parse_tool_crud(&tool.name);
        let tool_noun_entity = crud.as_ref().map(|(_, noun)| to_pascal_case(noun));

        // 1a. Inspect outputSchema (strongest structural evidence).
        if let Some(ref output_schema) = tool.output_schema {
            let defs = collect_defs(output_schema);
            if let Some((entity_name, obj_schema, key_field)) =
                extract_entity_from_output(output_schema, &defs, tool_noun_entity.as_deref())
            {
                let fields =
                    fields_from_object_schema(&obj_schema, &defs, &entity_name, 0);
                let entry = candidates.entry(entity_name).or_insert_with(|| {
                    CandidateEntity::new(format!("mcp:tool:{}", tool.name))
                });
                if entry.key_field.is_none() {
                    entry.key_field = Some(LeanString::from(key_field.as_str()));
                }
                entry.merge_fields(fields);
                if let Some((verb, _)) = &crud {
                    entry.crud_verbs.insert(verb_tag(*verb));
                }
            }
        }

        // 1b. Inspect CRUD inputSchemas (`create_*`, `update_*`, `get_*`, `delete_*`, `list_*`).
        if let Some((verb, ref noun)) = crud {
            let entity_name = to_pascal_case(noun);
            let defs = collect_defs(&tool.input_schema);
            match verb {
                CrudVerb::Create | CrudVerb::Update => {
                    if let Some(obj_schema) = unwrap_input_object(&tool.input_schema, &defs) {
                        let fields =
                            fields_from_object_schema(&obj_schema, &defs, &entity_name, 0);
                        if !fields.is_empty() {
                            let entry = candidates.entry(entity_name.clone()).or_insert_with(|| {
                                CandidateEntity::new(format!("mcp:tool:{}", tool.name))
                            });
                            if entry.key_field.is_none()
                                && let Some(kf) = detect_key_field(&obj_schema, &entity_name)
                            {
                                entry.key_field = Some(LeanString::from(kf.as_str()));
                            }
                            entry.merge_fields(fields);
                            entry.crud_verbs.insert(verb_tag(verb));
                        }
                    }
                }
                CrudVerb::Get | CrudVerb::Delete => {
                    if let Some(entry) = candidates.get_mut(&entity_name) {
                        entry.crud_verbs.insert(verb_tag(verb));
                    } else if let Some(key_prop) = detect_input_key_prop(&tool.input_schema, noun) {
                        let entry = candidates.entry(entity_name.clone()).or_insert_with(|| {
                            CandidateEntity::new(format!("mcp:tool:{}", tool.name))
                        });
                        entry.crud_verbs.insert(verb_tag(verb));
                        if entry.key_field.is_none() {
                            entry.key_field = Some(LeanString::from(key_prop.as_str()));
                        }
                    }
                }
                CrudVerb::List | CrudVerb::Viewer => {
                    if let Some(entry) = candidates.get_mut(&entity_name) {
                        entry.crud_verbs.insert(verb_tag(verb));
                    }
                }
            }
        }
    }

    // Pass 2: Materialize EntityTypes from candidates that have identity or CRUD operations.
    let mut graph = EntityGraph::new();
    let mut entity_names: FxHashSet<LeanString> = FxHashSet::default();

    for (name, mut cand) in candidates {
        // Require either a detected key field OR at least a create/update + fields.
        let has_fields = !cand.fields.is_empty();
        let has_crud = !cand.crud_verbs.is_empty();
        if cand.key_field.is_none() && !(has_fields && has_crud) {
            continue;
        }
        // Avoid turning a bare `get_something` with zero fields into an empty entity unless
        // another tool or resource template backs it.
        if !has_fields && cand.crud_verbs.len() < 2 {
            continue;
        }

        let key_field = cand
            .key_field
            .unwrap_or_else(|| LeanString::from("id"));

        // Ensure the key field itself is declared in `fields`.
        if !cand.fields.contains_key(key_field.as_str()) {
            let id_scalar = Scalar::new(ScalarKind::Id)
                .with_semantic(crate::type_detector::FieldType::Uuid);
            cand.fields.insert(
                key_field.to_string(),
                FieldDef::new(key_field.clone(), ValueSpec::Scalar(id_scalar), false),
            );
        }

        let mut entity = EntityType::new(
            name.as_str(),
            CompositeKey::single(key_field),
            Provenance::new(Rule::CollectionItemPair, cand.provenance_detail),
        );
        entity.typename = Some(LeanString::from(name.as_str()));
        entity.fields = cand.fields.into_values().collect();
        entity_names.insert(LeanString::from(name.as_str()));
        graph.insert(entity);
    }

    // Pass 3: Link foreign key fields (`<target>_id` / `<target>Id`) between inferred entities.
    apply_foreign_keys(&mut graph, &entity_names);

    // Pass 4: Correlate resourceTemplates (`users://{id}`) with inferred entities.
    let resource_bindings = correlate_resource_templates(&manifest.resource_templates, &graph);

    McpInference {
        graph,
        resource_bindings,
    }
}

fn verb_tag(verb: CrudVerb) -> u8 {
    match verb {
        CrudVerb::Create => 1,
        CrudVerb::Get => 2,
        CrudVerb::List => 3,
        CrudVerb::Update => 4,
        CrudVerb::Delete => 5,
        CrudVerb::Viewer => 6,
    }
}

fn apply_foreign_keys(graph: &mut EntityGraph, entity_names: &FxHashSet<LeanString>) {
    let names_list: Vec<LeanString> = graph.entities().map(|e| e.name.clone()).collect();
    for entity_name in names_list {
        let Some(entity) = graph.get_mut(entity_name.as_str()) else {
            continue;
        };
        let own_key = entity.key.as_single().cloned();
        for field in &mut entity.fields {
            if own_key.as_ref().is_some_and(|k| k == &field.name) {
                continue;
            }
            if field.relation().is_some() {
                continue;
            }
            if !matches!(field.value, ValueSpec::Scalar(_)) {
                continue;
            }
            if let Some(target) = foreign_key_target(field.name.as_str(), &entity_name, entity_names)
            {
                let fk_name = field.name.clone();
                field.value = ValueSpec::Relation(Box::new(Relation::new(
                    target,
                    Cardinality::One,
                    Carrier::ForeignKey(fk_name.clone()),
                    Confidence::HEURISTIC,
                    Provenance::new(
                        Rule::ForeignKeyName,
                        format!("{entity_name}.{fk_name}"),
                    ),
                )));
            }
        }
    }
}

fn foreign_key_target(
    field_name: &str,
    owner: &str,
    entity_names: &FxHashSet<LeanString>,
) -> Option<LeanString> {
    let snake = to_snake_case(field_name);
    let stem = snake.strip_suffix("_id")?;
    if stem.is_empty() {
        return None;
    }
    let candidate = to_pascal_case(stem);
    if candidate.eq_ignore_ascii_case(owner) {
        return None;
    }
    entity_names
        .iter()
        .find(|e| e.eq_ignore_ascii_case(&candidate))
        .cloned()
}

/// Correlate MCP `resourceTemplates` (`users://{id}`, `orders://{order_id}`)
/// with entities present in `graph`.
#[must_use]
pub fn correlate_resource_templates(
    templates: &[McpResourceTemplateDef],
    graph: &EntityGraph,
) -> Vec<ResourceBinding> {
    let mut bindings = Vec::new();
    for tmpl in templates {
        let params = extract_uri_template_params(&tmpl.uri_template);
        let Some(key_param) = params.last() else {
            continue;
        };

        if let Some(entity) = match_template_to_entity(&tmpl.uri_template, &tmpl.name, key_param, graph)
        {
            bindings.push(ResourceBinding {
                uri_template: LeanString::from(tmpl.uri_template.as_str()),
                entity,
                key_param: LeanString::from(key_param.as_str()),
            });
        }
    }
    bindings
}

fn extract_uri_template_params(template: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = template;
    while let Some((_, after_open)) = rest.split_once('{') {
        let Some((expr, after_close)) = after_open.split_once('}') else {
            break;
        };
        let clean = expr.strip_prefix('+').unwrap_or(expr).trim();
        if !clean.is_empty() {
            out.push(clean.to_string());
        }
        rest = after_close;
    }
    out
}

fn match_template_to_entity(
    uri_template: &str,
    template_name: &str,
    key_param: &str,
    graph: &EntityGraph,
) -> Option<LeanString> {
    // Collect candidate noun tokens from:
    // 1. URI scheme (`users://{id}` -> `users` -> `User`)
    // 2. Literal path segments before the `{param}` (`api://v1/orders/{id}` -> `orders` -> `Order`)
    // 3. Key param prefix (`order_id` -> `Order`)
    // 4. Template display name (`Order Details` -> `Order`)
    let mut candidates = Vec::new();

    if let Some((scheme, rest)) = uri_template.split_once("://") {
        // Check literal segments from right to left first (more specific than scheme)
        let literal_segs: Vec<&str> = rest
            .split('/')
            .filter(|s| !s.is_empty() && !s.contains('{'))
            .collect();
        for seg in literal_segs.into_iter().rev() {
            candidates.push(singularize(&to_snake_case(seg)));
        }
        candidates.push(singularize(&to_snake_case(scheme)));
    }

    let param_snake = to_snake_case(key_param);
    if let Some(stem) = param_snake.strip_suffix("_id")
        && !stem.is_empty()
    {
        candidates.push(singularize(stem));
    }

    for token in template_name.split(|c: char| !c.is_ascii_alphanumeric()) {
        if !token.is_empty() {
            candidates.push(singularize(&token.to_ascii_lowercase()));
        }
    }

    for cand in candidates {
        let pascal = to_pascal_case(&cand);
        if let Some(entity) = graph
            .entities()
            .find(|e| e.name.eq_ignore_ascii_case(&pascal))
        {
            return Some(entity.name.clone());
        }
    }
    None
}

// ---------------------------------------------------------------------------
// JSON Schema inspection & ValueSpec conversion
// ---------------------------------------------------------------------------

pub(crate) fn collect_defs(schema: &JsonValue) -> JsonMap<String, JsonValue> {
    let mut defs = JsonMap::new();
    let Some(obj) = schema.as_object() else {
        return defs;
    };
    for key in ["$defs", "definitions"] {
        if let Some(map) = obj.get(key).and_then(JsonValue::as_object) {
            for (k, v) in map {
                defs.insert(k.clone(), v.clone());
            }
        }
    }
    defs
}

pub(crate) fn resolve_ref<'a>(
    schema: &'a JsonValue,
    defs: &'a JsonMap<String, JsonValue>,
    depth: usize,
) -> (&'a JsonValue, Option<&'a str>) {
    if depth >= MAX_REF_DEPTH {
        return (schema, None);
    }
    if let Some(pointer) = schema.get("$ref").and_then(JsonValue::as_str)
        && let Some(name) = pointer
            .strip_prefix("#/$defs/")
            .or_else(|| pointer.strip_prefix("#/definitions/"))
            .or_else(|| pointer.strip_prefix("#/components/schemas/"))
        && let Some(target) = defs.get(name)
    {
        let (resolved, inner_name) = resolve_ref(target, defs, depth + 1);
        return (resolved, inner_name.or(Some(name)));
    }
    (schema, None)
}

fn extract_entity_from_output(
    schema: &JsonValue,
    defs: &JsonMap<String, JsonValue>,
    tool_noun: Option<&str>,
) -> Option<(String, JsonValue, String)> {
    let (resolved, ref_name) = resolve_ref(schema, defs, 0);
    let obj = resolved.as_object()?;

    // Direct array of entity objects
    if is_array_schema(obj)
        && let Some(items) = obj.get("items")
    {
        let (item_schema, item_ref) = resolve_ref(items, defs, 0);
        if let Some(name) = entity_name_for_object(item_schema, item_ref, tool_noun)
            && let Some(key) = detect_key_field(item_schema, &name)
        {
            return Some((name, item_schema.clone(), key));
        }
    }

    // Direct entity object
    if is_object_schema(obj) {
        if let Some(name) = entity_name_for_object(resolved, ref_name, tool_noun)
            && let Some(key) = detect_key_field(resolved, &name)
        {
            return Some((name, resolved.clone(), key));
        }

        // Wrapped envelope: `{ "items": [Entity], "total": ... }` or `{ "user": Entity }`
        if let Some(props) = obj.get("properties").and_then(JsonValue::as_object) {
            for (prop_name, prop_schema) in props {
                let (p_resolved, p_ref) = resolve_ref(prop_schema, defs, 0);
                let Some(p_obj) = p_resolved.as_object() else {
                    continue;
                };
                if is_array_schema(p_obj)
                    && let Some(items) = p_obj.get("items")
                {
                    let (item_schema, item_ref) = resolve_ref(items, defs, 0);
                    let fallback = tool_noun
                        .map(str::to_string)
                        .or_else(|| {
                            let s = singularize(&to_snake_case(prop_name));
                            (!matches!(s.as_str(), "item" | "entry" | "result" | "data" | "record"))
                                .then(|| to_pascal_case(&s))
                        });
                    if let Some(name) =
                        entity_name_for_object(item_schema, item_ref, fallback.as_deref())
                        && let Some(key) = detect_key_field(item_schema, &name)
                    {
                        return Some((name, item_schema.clone(), key));
                    }
                }
                if is_object_schema(p_obj) {
                    let fallback = tool_noun
                        .map(str::to_string)
                        .or_else(|| {
                            let s = singularize(&to_snake_case(prop_name));
                            (!matches!(s.as_str(), "data" | "result" | "payload"))
                                .then(|| to_pascal_case(&s))
                        });
                    if let Some(name) =
                        entity_name_for_object(p_resolved, p_ref, fallback.as_deref())
                        && let Some(key) = detect_key_field(p_resolved, &name)
                    {
                        return Some((name, p_resolved.clone(), key));
                    }
                }
            }
        }
    }

    None
}

fn unwrap_input_object(
    schema: &JsonValue,
    defs: &JsonMap<String, JsonValue>,
) -> Option<JsonValue> {
    let (resolved, _) = resolve_ref(schema, defs, 0);
    let obj = resolved.as_object()?;
    let props = obj.get("properties").and_then(JsonValue::as_object)?;
    if props.is_empty() {
        return None;
    }
    // Single wrapper object like `{ "input": { ... } }` or `{ "data": { ... } }`
    if props.len() == 1
        && let Some((key, inner)) = props.iter().next()
        && matches!(key.as_str(), "input" | "data" | "payload" | "body")
    {
        let (inner_resolved, _) = resolve_ref(inner, defs, 0);
        if inner_resolved
            .as_object()
            .and_then(|o| o.get("properties"))
            .is_some()
        {
            return Some(inner_resolved.clone());
        }
    }
    Some(resolved.clone())
}

fn entity_name_for_object(
    schema: &JsonValue,
    ref_name: Option<&str>,
    fallback: Option<&str>,
) -> Option<String> {
    if let Some(title) = schema
        .get("title")
        .and_then(JsonValue::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(to_pascal_case(title));
    }
    if let Some(r) = ref_name.filter(|s| !s.is_empty()) {
        return Some(to_pascal_case(r));
    }
    fallback.map(str::to_string)
}

fn detect_key_field(schema: &JsonValue, entity_name: &str) -> Option<String> {
    let props = schema.get("properties").and_then(JsonValue::as_object)?;
    if props.contains_key("id") {
        return Some("id".to_string());
    }
    let entity_id = format!("{}_id", to_snake_case(entity_name));
    if props.contains_key(&entity_id) {
        return Some(entity_id);
    }
    let entity_id_camel = format!("{}Id", to_camel_case(entity_name));
    if props.contains_key(&entity_id_camel) {
        return Some(entity_id_camel);
    }
    for candidate in ["uuid", "guid"] {
        if props.contains_key(candidate) {
            return Some(candidate.to_string());
        }
    }
    None
}

fn detect_input_key_prop(schema: &JsonValue, noun: &str) -> Option<String> {
    let props = schema.get("properties").and_then(JsonValue::as_object)?;
    if props.contains_key("id") {
        return Some("id".to_string());
    }
    let noun_id = format!("{}_id", to_snake_case(noun));
    if props.contains_key(&noun_id) {
        return Some("id".to_string());
    }
    if props.contains_key("uuid") {
        return Some("uuid".to_string());
    }
    None
}

fn is_object_schema(obj: &JsonMap<String, JsonValue>) -> bool {
    if obj.contains_key("properties") {
        return true;
    }
    has_json_type(obj, "object")
}

fn is_array_schema(obj: &JsonMap<String, JsonValue>) -> bool {
    if obj.contains_key("items") {
        return true;
    }
    has_json_type(obj, "array")
}

fn has_json_type(obj: &JsonMap<String, JsonValue>, expected: &str) -> bool {
    match obj.get("type") {
        Some(JsonValue::String(s)) => s == expected,
        Some(JsonValue::Array(arr)) => arr.iter().any(|v| v.as_str() == Some(expected)),
        _ => false,
    }
}

fn is_nullable_schema(obj: &JsonMap<String, JsonValue>) -> bool {
    if obj.get("nullable").and_then(JsonValue::as_bool) == Some(true) {
        return true;
    }
    if let Some(JsonValue::Array(arr)) = obj.get("type")
        && arr.iter().any(|v| v.as_str() == Some("null"))
    {
        return true;
    }
    false
}

fn fields_from_object_schema(
    schema: &JsonValue,
    defs: &JsonMap<String, JsonValue>,
    owner: &str,
    depth: usize,
) -> Vec<FieldDef> {
    let Some(obj) = schema.as_object() else {
        return Vec::new();
    };
    let required: FxHashSet<&str> = obj
        .get("required")
        .and_then(JsonValue::as_array)
        .map_or_default(|arr| arr.iter().filter_map(JsonValue::as_str).collect());

    let Some(props) = obj.get("properties").and_then(JsonValue::as_object) else {
        return Vec::new();
    };

    let mut sorted_keys: Vec<&String> = props.keys().collect();
    sorted_keys.sort();

    sorted_keys
        .into_iter()
        .filter_map(|prop_name| {
            let prop_schema = props.get(prop_name)?;
            let (resolved, _) = resolve_ref(prop_schema, defs, 0);
            let nullable = resolved
                .as_object()
                .is_some_and(is_nullable_schema);
            let value = json_schema_to_value_spec_inner(
                resolved,
                defs,
                prop_name.as_str(),
                owner,
                depth,
            );
            let field = FieldDef::new(prop_name.as_str(), value, nullable);
            Some(if required.contains(prop_name.as_str()) {
                field
            } else {
                field.optional()
            })
        })
        .collect()
}

/// Convert a raw JSON Schema `serde_json::Value` into a [`ValueSpec`] suitable
/// for seeded deterministic synthesis via [`crate::core::world::store::values::generate`].
#[must_use]
pub fn json_schema_to_value_spec(
    schema: &JsonValue,
    defs: &JsonMap<String, JsonValue>,
    field_name: &str,
    owner: &str,
) -> ValueSpec {
    json_schema_to_value_spec_inner(schema, defs, field_name, owner, 0)
}

fn json_schema_to_value_spec_inner(
    schema: &JsonValue,
    defs: &JsonMap<String, JsonValue>,
    field_name: &str,
    owner: &str,
    depth: usize,
) -> ValueSpec {
    let (resolved, _) = resolve_ref(schema, defs, 0);
    let Some(obj) = resolved.as_object() else {
        return ValueSpec::Scalar(Scalar::new(ScalarKind::String));
    };

    // Constant value
    if let Some(const_val) = obj.get("const") {
        let kind = scalar_kind_from_value(const_val);
        return ValueSpec::Scalar(
            Scalar::new(kind)
                .with_semantic(crate::type_detector::FieldType::Constant(const_val.clone())),
        );
    }

    // Enum values (strings)
    if let Some(enum_arr) = obj.get("enum").and_then(JsonValue::as_array) {
        let strings: Vec<LeanString> = enum_arr
            .iter()
            .filter_map(|v| v.as_str().map(LeanString::from))
            .collect();
        if !strings.is_empty() {
            return ValueSpec::Enum(strings);
        }
    }

    // Composition: merge `allOf`, or pick first branch of `oneOf`/`anyOf`.
    if let Some(all_of) = obj.get("allOf").and_then(JsonValue::as_array)
        && !all_of.is_empty()
        && depth < MAX_EMBED_DEPTH
    {
        let mut merged_fields = BTreeMap::new();
        for branch in all_of {
            let (b_res, _) = resolve_ref(branch, defs, 0);
            for field in fields_from_object_schema(b_res, defs, owner, depth + 1) {
                merged_fields.entry(field.name.to_string()).or_insert(field);
            }
        }
        if !merged_fields.is_empty() {
            return ValueSpec::Embedded(merged_fields.into_values().collect());
        }
    }

    for comp_key in ["oneOf", "anyOf"] {
        if let Some(branches) = obj.get(comp_key).and_then(JsonValue::as_array)
            && let Some(first) = branches.iter().find(|b| {
                b.get("type").and_then(JsonValue::as_str) != Some("null")
            })
            && depth < MAX_EMBED_DEPTH
        {
            return json_schema_to_value_spec_inner(first, defs, field_name, owner, depth + 1);
        }
    }

    if is_array_schema(obj) {
        let item_spec = if depth >= MAX_EMBED_DEPTH {
            ValueSpec::Scalar(Scalar::new(ScalarKind::String))
        } else if let Some(items) = obj.get("items") {
            json_schema_to_value_spec_inner(items, defs, field_name, owner, depth + 1)
        } else {
            ValueSpec::Scalar(Scalar::new(ScalarKind::String))
        };
        return ValueSpec::List(Box::new(item_spec));
    }

    if is_object_schema(obj) {
        if depth >= MAX_EMBED_DEPTH {
            return ValueSpec::Embedded(Vec::new());
        }
        let fields = fields_from_object_schema(resolved, defs, owner, depth + 1);
        return ValueSpec::Embedded(fields);
    }

    let kind = primary_scalar_kind(obj, field_name);
    let constraints = constraints_from_json(obj);
    let mut scalar = Scalar::new(kind.clone())
        .with_shape(text_shape_of(field_name))
        .with_constraints(constraints);

    let mut examples: Vec<JsonValue> = obj
        .get("examples")
        .and_then(JsonValue::as_array)
        .cloned()
        .unwrap_or_default();
    if let Some(ex) = obj.get("example") {
        examples.push(ex.clone());
    }
    examples.retain(|v| !v.is_null());

    let declared_type = obj
        .get("title")
        .and_then(JsonValue::as_str)
        .unwrap_or(match kind {
            ScalarKind::Int => "integer",
            ScalarKind::Float => "number",
            ScalarKind::Boolean => "boolean",
            ScalarKind::Id => "ID",
            _ => "string",
        });
    let format = obj.get("format").and_then(JsonValue::as_str);

    if let Some(semantic) = semantic_of(field_name, declared_type, format, owner, &examples)
        && semantic_fits(&kind, &semantic)
    {
        scalar = scalar.with_semantic(semantic);
    }

    ValueSpec::Scalar(scalar)
}

fn primary_scalar_kind(obj: &JsonMap<String, JsonValue>, field_name: &str) -> ScalarKind {
    let type_str = match obj.get("type") {
        Some(JsonValue::String(s)) => Some(s.as_str()),
        Some(JsonValue::Array(arr)) => arr
            .iter()
            .filter_map(JsonValue::as_str)
            .find(|t| *t != "null"),
        _ => None,
    };

    match type_str {
        Some("integer") => ScalarKind::Int,
        Some("number") => ScalarKind::Float,
        Some("boolean") => ScalarKind::Boolean,
        Some("string") => {
            if field_name.eq_ignore_ascii_case("id") {
                ScalarKind::Id
            } else {
                ScalarKind::String
            }
        }
        _ => ScalarKind::String,
    }
}

fn scalar_kind_from_value(val: &JsonValue) -> ScalarKind {
    match val {
        JsonValue::Bool(_) => ScalarKind::Boolean,
        JsonValue::Number(n) if n.is_i64() || n.is_u64() => ScalarKind::Int,
        JsonValue::Number(_) => ScalarKind::Float,
        _ => ScalarKind::String,
    }
}

fn constraints_from_json(obj: &JsonMap<String, JsonValue>) -> Constraints {
    let min = obj
        .get("minimum")
        .and_then(JsonValue::as_f64)
        .or_else(|| {
            obj.get("exclusiveMinimum")
                .and_then(JsonValue::as_f64)
                .map(|v| v + 1.0)
        });
    let max = obj
        .get("maximum")
        .and_then(JsonValue::as_f64)
        .or_else(|| {
            obj.get("exclusiveMaximum")
                .and_then(JsonValue::as_f64)
                .map(|v| v - 1.0)
        });
    let min_length = obj
        .get("minLength")
        .and_then(JsonValue::as_u64)
        .and_then(|n| usize::try_from(n).ok());
    let max_length = obj
        .get("maxLength")
        .and_then(JsonValue::as_u64)
        .and_then(|n| usize::try_from(n).ok());
    let pattern = obj
        .get("pattern")
        .and_then(JsonValue::as_str)
        .map(LeanString::from);
    let format = obj
        .get("format")
        .and_then(JsonValue::as_str)
        .map(LeanString::from);

    Constraints {
        min,
        max,
        min_length,
        max_length,
        pattern,
        format,
    }
}

// ---------------------------------------------------------------------------
// Naming helpers
// ---------------------------------------------------------------------------

/// Convert camelCase, PascalCase, kebab-case, or space-separated text to `snake_case`.
#[must_use]
pub fn to_snake_case(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() + 4);
    let mut prev_lower_or_digit = false;
    let mut prev_sep = true;

    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            if ch.is_ascii_uppercase() {
                if prev_lower_or_digit && !prev_sep {
                    out.push('_');
                }
                out.push(ch.to_ascii_lowercase());
                prev_lower_or_digit = false;
            } else {
                out.push(ch);
                prev_lower_or_digit = true;
            }
            prev_sep = false;
        } else if !prev_sep && !out.is_empty() {
            out.push('_');
            prev_sep = true;
            prev_lower_or_digit = false;
        }
    }

    while out.ends_with('_') {
        out.pop();
    }
    out
}

/// Convert `snake_case`, `kebab-case`, or space-separated text to `PascalCase`.
#[must_use]
pub fn to_pascal_case(raw: &str) -> String {
    let snake = to_snake_case(raw);
    let mut out = String::with_capacity(snake.len());
    for part in snake.split('_').filter(|p| !p.is_empty()) {
        let mut chars = part.chars();
        if let Some(first) = chars.next() {
            out.push(first.to_ascii_uppercase());
            out.extend(chars);
        }
    }
    out
}

fn to_camel_case(raw: &str) -> String {
    let pascal = to_pascal_case(raw);
    let mut chars = pascal.chars();
    match chars.next() {
        Some(first) => {
            let mut out = String::with_capacity(pascal.len());
            out.push(first.to_ascii_lowercase());
            out.extend(chars);
            out
        }
        None => String::new(),
    }
}

/// Best-effort English singularization for entity nouns (`orders` -> `order`,
/// `entries` -> `entry`, `statuses` -> `status`).
#[must_use]
pub fn singularize(word: &str) -> String {
    let lower = word.to_ascii_lowercase();
    if lower.len() <= 3 {
        return lower;
    }
    if let Some(stem) = lower.strip_suffix("ies")
        && stem.len() >= 2
    {
        return format!("{stem}y");
    }
    for suffix in ["sses", "shes", "ches", "xes", "zes"] {
        if let Some(stem) = lower.strip_suffix(suffix) {
            let keep = suffix.strip_suffix("es").unwrap_or("");
            return format!("{stem}{keep}");
        }
    }
    if let Some(stem) = lower.strip_suffix("statuses") {
        return format!("{stem}status");
    }
    if lower.ends_with("ss") || lower.ends_with("us") || lower.ends_with("is") {
        return lower;
    }
    if let Some(stem) = lower.strip_suffix('s') {
        return stem.to_string();
    }
    lower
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
    use serde_json::json;

    #[test]
    fn infers_entities_foreign_keys_and_resource_templates() {
        let manifest = McpManifest::from_value(&json!({
            "serverInfo": { "name": "shop-mcp", "version": "1.0.0" },
            "tools": [
                {
                    "name": "list_users",
                    "inputSchema": { "type": "object", "properties": {} },
                    "outputSchema": {
                        "type": "object",
                        "properties": {
                            "users": {
                                "type": "array",
                                "items": {
                                    "type": "object",
                                    "title": "User",
                                    "required": ["id", "email"],
                                    "properties": {
                                        "id": { "type": "string", "format": "uuid" },
                                        "email": { "type": "string", "format": "email" },
                                        "role": { "type": "string", "enum": ["admin", "member"] }
                                    }
                                }
                            }
                        }
                    }
                },
                {
                    "name": "get_order",
                    "inputSchema": {
                        "type": "object",
                        "required": ["id"],
                        "properties": { "id": { "type": "string" } }
                    },
                    "outputSchema": {
                        "type": "object",
                        "title": "Order",
                        "required": ["id", "user_id", "total"],
                        "properties": {
                            "id": { "type": "string" },
                            "user_id": { "type": "string" },
                            "total": { "type": "number" }
                        }
                    }
                }
            ],
            "resourceTemplates": [
                {
                    "uriTemplate": "users://{id}",
                    "name": "User Record",
                    "mimeType": "application/json"
                }
            ]
        }))
        .unwrap();

        let inference = to_entity_graph(&manifest);
        assert!(inference.graph.contains("User"));
        assert!(inference.graph.contains("Order"));

        let order = inference.graph.get("Order").unwrap();
        let fk = order.field("user_id").unwrap();
        assert_eq!(
            fk.relation().map(|r| r.target.as_str()),
            Some("User"),
            "user_id should resolve as FK to User"
        );

        assert_eq!(inference.resource_bindings.len(), 1);
        assert_eq!(inference.resource_bindings[0].entity.as_str(), "User");
        assert_eq!(inference.resource_bindings[0].key_param.as_str(), "id");
    }
}
