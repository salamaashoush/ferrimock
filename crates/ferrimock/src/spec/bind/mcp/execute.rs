//! Executing an MCP `tools/call` against the shared [`World`] or
//! deterministically synthesizing responses from `outputSchema`.
//!
//! Enforces `behaviour.validate` (`Strict` / `Request` / `Response` / `Warn`)
//! using [`crate::spec::validate::validate_value_against_json_schema`] and
//! records violations into `World` (visible in `/__ferrimock/contract/violations`).

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use lean_string::LeanString;
use serde_json::{Map as JsonMap, Value as JsonValue, json};
use sha2::{Digest, Sha256};

use crate::config::serve::Behaviour;
use crate::core::world::model::{ScalarKind, ValueSpec};
use crate::core::world::store::values::{ValueSeed, generate};
use crate::core::world::viewer::Credential;
use crate::core::{EntityQuery, World};
use crate::mcp::protocol::{
    ERR_INTERNAL, ERR_INVALID_PARAMS, McpToolDef, json_rpc_error, json_rpc_result,
};
use crate::spec::bind::plan::RootPlan;
use crate::spec::infer::mcp::entities::{collect_defs, json_schema_to_value_spec, resolve_ref};
use crate::spec::validate::{
    ContractViolationRecord, ValidationDirection, record_violation,
    validate_value_against_json_schema,
};
use crate::types::RequestContext;

const LIMIT_ARGS: [&str; 6] = ["limit", "per_page", "page_size", "first", "count", "take"];
const OFFSET_ARGS: [&str; 4] = ["offset", "skip", "start", "from"];
const PAGE_ARGS: [&str; 2] = ["page", "page_number"];
const SORT_ARGS: [&str; 4] = ["sort", "sort_by", "order_by", "orderBy"];

const TOTAL_SLOTS: [&str; 5] = ["total", "total_count", "totalCount", "count", "size"];

/// Classification coverage summary for an [`super::McpBackend`].
#[derive(Debug, Default)]
pub struct McpCoverage {
    classified: Vec<String>,
    unclassified: Vec<String>,
    fallback_hits: AtomicU64,
}

impl McpCoverage {
    #[must_use]
    pub fn classified(&self) -> &[String] {
        &self.classified
    }

    #[must_use]
    pub fn unclassified(&self) -> &[String] {
        &self.unclassified
    }

    #[must_use]
    pub fn fallback_hits(&self) -> u64 {
        self.fallback_hits.load(Ordering::Relaxed)
    }

    pub(super) fn record(&mut self, name: &str, plan: &RootPlan) {
        if plan.is_classified() {
            self.classified.push(name.to_string());
        } else {
            self.unclassified.push(name.to_string());
        }
    }
}

/// What a property inside a list tool's `outputSchema` holds.
#[derive(Debug, Clone)]
pub enum ListEnvelopeSlot {
    Records,
    Total,
    Limit,
    Offset,
    HasNext,
    Declared(Arc<ValueSpec>),
}

/// Output of executing one MCP `tools/call` request.
#[derive(Debug, Clone)]
pub struct ToolExecutionResponse {
    /// Complete JSON-RPC 2.0 response payload (`result` or `error`).
    pub rpc_payload: JsonValue,
    /// Summary warning lines populated in `ValidationMode::Warn`.
    pub warnings: Vec<String>,
}

/// One MCP tool bound to the shared [`World`].
pub struct BoundTool {
    pub def: McpToolDef,
    pub plan: RootPlan,
    pub world: Arc<World>,
    pub behaviour: Behaviour,
    /// Pre-compiled `ValueSpec` for `outputSchema` (used by unclassified tools
    /// and envelope extras).
    pub declared_output: Option<Arc<ValueSpec>>,
    /// List envelope layout when `plan` is [`RootPlan::List`].
    pub envelope_fields: Vec<(LeanString, ListEnvelopeSlot)>,
    pub coverage: Arc<McpCoverage>,
}

impl BoundTool {
    /// Build a [`BoundTool`] from a tool definition and its classified [`RootPlan`].
    #[must_use]
    pub fn new(
        def: McpToolDef,
        plan: RootPlan,
        world: Arc<World>,
        behaviour: Behaviour,
        coverage: Arc<McpCoverage>,
    ) -> Self {
        let declared_output = def.output_schema.as_ref().map(|schema| {
            let defs = collect_defs(schema);
            Arc::new(json_schema_to_value_spec(
                schema,
                &defs,
                def.name.as_str(),
                def.name.as_str(),
            ))
        });

        let envelope_fields = match (&plan, def.output_schema.as_ref()) {
            (RootPlan::List { payload_field, .. }, Some(schema)) => {
                build_list_envelope(schema, payload_field.as_ref(), def.name.as_str())
            }
            _ => Vec::new(),
        };

        Self {
            def,
            plan,
            world,
            behaviour,
            declared_output,
            envelope_fields,
            coverage,
        }
    }

    /// Execute `tools/call` for this tool.
    #[must_use]
    pub fn execute(
        &self,
        req_id: &JsonValue,
        params: &JsonValue,
        ctx: &RequestContext,
        mcp_path: &str,
    ) -> ToolExecutionResponse {
        let args = params
            .get("arguments")
            .cloned()
            .unwrap_or_else(|| json!({}));
        let mut warnings = Vec::new();
        let mode = self.behaviour.validate;

        // 1. Request `inputSchema` validation
        if mode.validates_request() {
            let violations = validate_value_against_json_schema(
                &self.def.input_schema,
                &args,
                ValidationDirection::Request,
            );
            if !violations.is_empty() {
                let record = ContractViolationRecord::new(
                    self.def.name.as_str(),
                    "MCP:tools/call",
                    mcp_path,
                    ValidationDirection::Request,
                    400,
                    violations.clone(),
                );
                if mode.is_warn() {
                    warnings.extend(record.summary_lines());
                }
                record_violation(&self.world, record);
                if mode.rejects_request() {
                    let rpc = json_rpc_error(
                        req_id,
                        ERR_INVALID_PARAMS,
                        format!("Invalid arguments for tool '{}'", self.def.name),
                        Some(json!({ "violations": violations })),
                    );
                    return ToolExecutionResponse {
                        rpc_payload: rpc,
                        warnings,
                    };
                }
            }
        }

        // 2. Execute against World or deterministic outputSchema synthesis
        let (structured, is_error) = self.execute_plan(&args, ctx);

        // 3. Response `outputSchema` validation
        if !is_error
            && mode.validates_response()
            && let Some(ref out_schema) = self.def.output_schema
        {
            let violations = validate_value_against_json_schema(
                out_schema,
                &structured,
                ValidationDirection::Response,
            );
            if !violations.is_empty() {
                let record = ContractViolationRecord::new(
                    self.def.name.as_str(),
                    "MCP:tools/call",
                    mcp_path,
                    ValidationDirection::Response,
                    500,
                    violations.clone(),
                );
                if mode.is_warn() {
                    warnings.extend(record.summary_lines());
                }
                record_violation(&self.world, record);
                if mode.rejects_response() {
                    let rpc = json_rpc_error(
                        req_id,
                        ERR_INTERNAL,
                        format!("Tool '{}' output violated outputSchema", self.def.name),
                        Some(json!({ "violations": violations })),
                    );
                    return ToolExecutionResponse {
                        rpc_payload: rpc,
                        warnings,
                    };
                }
            }
        }

        // 4. Emit MCP 2025-11-25 envelope with BOTH `structuredContent` AND JSON text block
        let rpc_payload = build_tool_result(req_id, structured, is_error);
        ToolExecutionResponse {
            rpc_payload,
            warnings,
        }
    }

    fn execute_plan(&self, args: &JsonValue, ctx: &RequestContext) -> (JsonValue, bool) {
        match &self.plan {
            RootPlan::Get {
                entity, key_arg, ..
            } => self.exec_get(entity.as_str(), key_arg.as_str(), args),
            RootPlan::List {
                entity,
                payload_field,
                ..
            } => self.exec_list(entity.as_str(), payload_field.as_ref(), args),
            RootPlan::Create {
                entity,
                input_arg,
                payload_field,
            } => self.exec_create(
                entity.as_str(),
                input_arg.as_deref(),
                payload_field.as_deref(),
                args,
            ),
            RootPlan::Update {
                entity,
                key_arg,
                input_arg,
                payload_field,
            } => self.exec_update(
                entity.as_str(),
                key_arg.as_str(),
                input_arg.as_deref(),
                payload_field.as_deref(),
                args,
            ),
            RootPlan::Delete {
                entity,
                key_arg,
                payload_field,
            } => self.exec_delete(
                entity.as_str(),
                key_arg.as_str(),
                payload_field.as_deref(),
                args,
            ),
            RootPlan::Viewer { entity, .. } => self.exec_viewer(entity.as_str(), ctx),
            RootPlan::Unclassified => {
                self.coverage.fallback_hits.fetch_add(1, Ordering::Relaxed);
                (self.synthesize_output(args), false)
            }
        }
    }

    fn exec_get(&self, entity: &str, key_arg: &str, args: &JsonValue) -> (JsonValue, bool) {
        let Some(key) = self.extract_key(entity, key_arg, args) else {
            return (
                json!({
                    "error": "missing_key",
                    "entity": entity,
                    "message": format!("Missing key argument '{key_arg}' for {entity}")
                }),
                true,
            );
        };

        match self.world.get_stored(entity, &key) {
            Some(record) => (record, false),
            None => (
                json!({
                    "error": "not_found",
                    "entity": entity,
                    "id": key,
                    "message": format!("{entity} '{key}' not found")
                }),
                true,
            ),
        }
    }

    fn exec_list(
        &self,
        entity: &str,
        payload_field: Option<&LeanString>,
        args: &JsonValue,
    ) -> (JsonValue, bool) {
        let query = self.build_entity_query(entity, args);
        let page = match self.world.list_stored(entity, &query) {
            Ok(p) => p,
            Err(e) => {
                return (
                    json!({
                        "error": "query_failed",
                        "entity": entity,
                        "message": e.to_string(),
                    }),
                    true,
                );
            }
        };

        let records_val = JsonValue::Array(page.records);

        if !self.envelope_fields.is_empty() {
            let mut map = JsonMap::new();
            let seed = ValueSeed::new(self.world.seed(), self.def.name.as_str(), 0);
            for (name, slot) in &self.envelope_fields {
                let val = match slot {
                    ListEnvelopeSlot::Records => records_val.clone(),
                    ListEnvelopeSlot::Total => json!(page.total),
                    ListEnvelopeSlot::Limit => json!(query.limit.unwrap_or(25)),
                    ListEnvelopeSlot::Offset => json!(query.skip),
                    ListEnvelopeSlot::HasNext => json!(page.has_next),
                    ListEnvelopeSlot::Declared(spec) => generate(spec, name.as_str(), seed),
                };
                map.insert(name.to_string(), val);
            }
            return (JsonValue::Object(map), false);
        }

        let field = payload_field.map_or("items", LeanString::as_str);
        let mut map = JsonMap::new();
        map.insert(field.to_string(), records_val);
        map.insert("total".to_string(), json!(page.total));
        (JsonValue::Object(map), false)
    }

    fn exec_create(
        &self,
        entity: &str,
        input_arg: Option<&str>,
        payload_field: Option<&str>,
        args: &JsonValue,
    ) -> (JsonValue, bool) {
        let values = match input_arg {
            Some(wrapper) => args.get(wrapper).cloned().unwrap_or_else(|| args.clone()),
            None => args.clone(),
        };

        match self.world.create_stored(entity, values) {
            Ok(created) => (wrap_payload(created, payload_field), false),
            Err(e) => (
                json!({
                    "error": "create_failed",
                    "entity": entity,
                    "message": e.to_string(),
                }),
                true,
            ),
        }
    }

    fn exec_update(
        &self,
        entity: &str,
        key_arg: &str,
        input_arg: Option<&str>,
        payload_field: Option<&str>,
        args: &JsonValue,
    ) -> (JsonValue, bool) {
        let Some(key) = self.extract_key(entity, key_arg, args) else {
            return (
                json!({
                    "error": "missing_key",
                    "entity": entity,
                    "message": format!("Missing key argument '{key_arg}' for {entity}")
                }),
                true,
            );
        };

        let patch = if let Some(wrapper) = input_arg {
            args.get(wrapper).cloned().unwrap_or_else(|| json!({}))
        } else {
            let mut map = args.as_object().cloned().unwrap_or_default();
            map.remove(key_arg);
            JsonValue::Object(map)
        };

        match self.world.update_stored(entity, &key, patch) {
            Ok(updated) => (wrap_payload(updated, payload_field), false),
            Err(e) => (
                json!({
                    "error": "update_failed",
                    "entity": entity,
                    "id": key,
                    "message": e.to_string(),
                }),
                true,
            ),
        }
    }

    fn exec_delete(
        &self,
        entity: &str,
        key_arg: &str,
        payload_field: Option<&str>,
        args: &JsonValue,
    ) -> (JsonValue, bool) {
        let Some(key) = self.extract_key(entity, key_arg, args) else {
            return (
                json!({
                    "error": "missing_key",
                    "entity": entity,
                    "message": format!("Missing key argument '{key_arg}' for {entity}")
                }),
                true,
            );
        };

        let existing = self.world.get_stored(entity, &key);
        if existing.is_none() {
            return (
                json!({
                    "error": "not_found",
                    "entity": entity,
                    "id": key,
                    "message": format!("{entity} '{key}' not found")
                }),
                true,
            );
        }

        match self.world.delete(entity, &key) {
            Ok(()) => {
                let result = if let Some(field) = payload_field
                    && let Some(prev) = existing
                {
                    let mut map = JsonMap::new();
                    map.insert(field.to_string(), prev);
                    map.insert("deleted".to_string(), json!(true));
                    JsonValue::Object(map)
                } else {
                    json!({
                        "deleted": true,
                        "entity": entity,
                        "id": key,
                    })
                };
                (result, false)
            }
            Err(e) => (
                json!({
                    "error": "delete_failed",
                    "entity": entity,
                    "id": key,
                    "message": e.to_string(),
                }),
                true,
            ),
        }
    }

    fn exec_viewer(&self, entity: &str, ctx: &RequestContext) -> (JsonValue, bool) {
        let store = self.world.store();
        let keys = store.keys(entity);
        let cred = Credential::read(&ctx.headers);
        let key = cred
            .bound_to(self.world.seed(), entity, &keys)
            .or_else(|| keys.first().cloned());

        if let Some(k) = key
            && let Some(record) = self.world.get_stored(entity, &k.to_string())
        {
            return (record, false);
        }
        (
            json!({
                "error": "not_found",
                "entity": entity,
                "message": format!("No {entity} records available in world")
            }),
            true,
        )
    }

    fn synthesize_output(&self, args: &JsonValue) -> JsonValue {
        let ordinal = args_ordinal(self.world.seed(), self.def.name.as_str(), args);
        if let Some(ref spec) = self.declared_output {
            let seed = ValueSeed::new(self.world.seed(), self.def.name.as_str(), ordinal);
            let value = generate(spec, self.def.name.as_str(), seed);
            if value.is_object() {
                return value;
            }
            return json!({ "value": value });
        }

        json!({
            "ok": true,
            "tool": self.def.name,
            "arguments": args,
        })
    }

    fn extract_key(&self, entity: &str, key_arg: &str, args: &JsonValue) -> Option<String> {
        if let Some(val) = args.get(key_arg).and_then(value_as_key_string) {
            return Some(val);
        }
        let graph = self.world.graph();
        if let Some(entity_key) = graph.get(entity).and_then(|e| e.key.as_single())
            && entity_key.as_str() != key_arg
            && let Some(val) = args.get(entity_key.as_str()).and_then(value_as_key_string)
        {
            return Some(val);
        }
        if key_arg != "id"
            && let Some(val) = args.get("id").and_then(value_as_key_string)
        {
            return Some(val);
        }
        None
    }

    fn build_entity_query(&self, entity: &str, args: &JsonValue) -> EntityQuery {
        let mut query = EntityQuery::default();
        let Some(obj) = args.as_object() else {
            return query;
        };

        let mut limit: Option<usize> = None;
        let mut offset: Option<usize> = None;
        let mut page_num: Option<usize> = None;

        for name in LIMIT_ARGS {
            if let Some(n) = obj.get(name).and_then(value_as_usize) {
                limit = Some(n);
                break;
            }
        }
        for name in OFFSET_ARGS {
            if let Some(n) = obj.get(name).and_then(value_as_usize) {
                offset = Some(n);
                break;
            }
        }
        for name in PAGE_ARGS {
            if let Some(n) = obj.get(name).and_then(value_as_usize) {
                page_num = Some(n);
                break;
            }
        }
        for name in SORT_ARGS {
            if let Some(s) = obj.get(name).and_then(JsonValue::as_str)
                && !s.is_empty()
            {
                query.sort.push(s.to_string());
                break;
            }
        }

        query.limit = limit;
        query.skip = offset.unwrap_or_else(|| {
            page_num.filter(|&p| p > 1).map_or(0, |p| {
                p.saturating_sub(1).saturating_mul(limit.unwrap_or(25))
            })
        });

        let graph = self.world.graph();
        if let Some(entity_type) = graph.get(entity) {
            for (k, v) in obj {
                if v.is_null() {
                    continue;
                }
                if LIMIT_ARGS.contains(&k.as_str())
                    || OFFSET_ARGS.contains(&k.as_str())
                    || PAGE_ARGS.contains(&k.as_str())
                    || SORT_ARGS.contains(&k.as_str())
                {
                    continue;
                }
                if let Some(field) = entity_type.field(k.as_str()) {
                    let coerced = coerce_filter_value(v, &field.value);
                    query.filter.insert(k.clone(), coerced);
                }
            }
        }

        query
    }
}

fn build_tool_result(req_id: &JsonValue, structured: JsonValue, is_error: bool) -> JsonValue {
    let text = structured.to_string();
    let mut result = JsonMap::new();
    result.insert(
        "content".to_string(),
        json!([{
            "type": "text",
            "text": text,
        }]),
    );
    if structured.is_object() {
        result.insert("structuredContent".to_string(), structured);
    }
    if is_error {
        result.insert("isError".to_string(), JsonValue::Bool(true));
    }
    json_rpc_result(req_id, &JsonValue::Object(result))
}

fn wrap_payload(record: JsonValue, payload_field: Option<&str>) -> JsonValue {
    match payload_field {
        Some(field) => {
            let mut map = JsonMap::new();
            map.insert(field.to_string(), record);
            JsonValue::Object(map)
        }
        None => record,
    }
}

fn value_as_key_string(val: &JsonValue) -> Option<String> {
    match val {
        JsonValue::String(s) if !s.is_empty() => Some(s.clone()),
        JsonValue::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

fn value_as_usize(val: &JsonValue) -> Option<usize> {
    val.as_u64()
        .and_then(|n| usize::try_from(n).ok())
        .or_else(|| val.as_str().and_then(|s| s.parse::<usize>().ok()))
}

fn coerce_filter_value(val: &JsonValue, spec: &ValueSpec) -> JsonValue {
    if let (JsonValue::String(s), ValueSpec::Scalar(scalar)) = (val, spec) {
        match scalar.kind {
            ScalarKind::Int => {
                if let Ok(n) = s.parse::<i64>() {
                    return json!(n);
                }
            }
            ScalarKind::Float => {
                if let Ok(f) = s.parse::<f64>() {
                    return json!(f);
                }
            }
            ScalarKind::Boolean => {
                if let Ok(b) = s.parse::<bool>() {
                    return json!(b);
                }
            }
            _ => {}
        }
    }
    val.clone()
}

fn build_list_envelope(
    schema: &JsonValue,
    payload_field: Option<&LeanString>,
    tool_name: &str,
) -> Vec<(LeanString, ListEnvelopeSlot)> {
    let defs = collect_defs(schema);
    let (resolved, _) = resolve_ref(schema, &defs, 0);
    let Some(props) = resolved.get("properties").and_then(JsonValue::as_object) else {
        return Vec::new();
    };

    let records_key = payload_field.map(LeanString::as_str).or_else(|| {
        props.iter().find_map(|(k, v)| {
            let (r, _) = resolve_ref(v, &defs, 0);
            let is_arr = r.get("type").and_then(JsonValue::as_str) == Some("array")
                || r.get("items").is_some();
            is_arr.then_some(k.as_str())
        })
    });

    let Some(records_key) = records_key else {
        return Vec::new();
    };

    let mut slots = Vec::with_capacity(props.len());
    for (name, prop_schema) in props {
        let slot = if name == records_key {
            ListEnvelopeSlot::Records
        } else if TOTAL_SLOTS
            .iter()
            .any(|cand| cand.eq_ignore_ascii_case(name))
        {
            ListEnvelopeSlot::Total
        } else if LIMIT_ARGS
            .iter()
            .any(|cand| cand.eq_ignore_ascii_case(name))
        {
            ListEnvelopeSlot::Limit
        } else if OFFSET_ARGS
            .iter()
            .any(|cand| cand.eq_ignore_ascii_case(name))
        {
            ListEnvelopeSlot::Offset
        } else if matches!(
            name.to_ascii_lowercase().as_str(),
            "has_next" | "hasnext" | "has_more" | "hasmore"
        ) {
            ListEnvelopeSlot::HasNext
        } else {
            ListEnvelopeSlot::Declared(Arc::new(json_schema_to_value_spec(
                prop_schema,
                &defs,
                name.as_str(),
                tool_name,
            )))
        };
        slots.push((LeanString::from(name.as_str()), slot));
    }
    slots
}

/// Deterministically hash `(world_seed, tool_name, canonical_args)` to a `u64` ordinal.
#[must_use]
pub fn args_ordinal(world_seed: u64, tool_name: &str, args: &JsonValue) -> u64 {
    let canonical = canonicalize_json(args).to_string();
    let mut hasher = Sha256::new();
    hasher.update(world_seed.to_le_bytes());
    hasher.update(b":");
    hasher.update(tool_name.as_bytes());
    hasher.update(b":");
    hasher.update(canonical.as_bytes());
    let digest = hasher.finalize();
    let bytes: [u8; 8] = digest
        .get(..8)
        .and_then(|s| s.try_into().ok())
        .unwrap_or([0; 8]);
    u64::from_le_bytes(bytes)
}

fn canonicalize_json(value: &JsonValue) -> JsonValue {
    match value {
        JsonValue::Object(map) => {
            let sorted: BTreeMap<&String, JsonValue> =
                map.iter().map(|(k, v)| (k, canonicalize_json(v))).collect();
            let mut out = JsonMap::with_capacity(sorted.len());
            for (k, v) in sorted {
                out.insert(k.clone(), v);
            }
            JsonValue::Object(out)
        }
        JsonValue::Array(arr) => JsonValue::Array(arr.iter().map(canonicalize_json).collect()),
        other => other.clone(),
    }
}
