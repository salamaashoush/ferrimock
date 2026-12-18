//! Lockstep bidirectional differential refinement (`--against`) & metamorphic oracles.
//!
//! Implements Tretmans `ioco`-inspired bidirectional differential refinement between
//! a local in-process [`MockRegistry`] and a live HTTP server (`target_url`):
//! - **Lockstep Dual Execution ($\theta_M \ne \theta_S$):** Drives abstract symbolic
//!   sequences simultaneously against local `MockMatcher` and live `reqwest::Client`,
//!   binding concrete resource IDs into separate environments $\theta_M$ and $\theta_S$.
//! - **LIFO Cleanup Stack:** In [`DiffMode::Sandbox`], every created live resource is
//!   recorded on a LIFO cleanup stack and unconditionally deleted on exit.
//! - **6-Tier Conformance Oracle:**
//!   1. `V070` Availability (no `5xx`, valid UTF-8/JSON, within timeout)
//!   2. `V071` OpenAPI Contract (`ContractValidator::validate_response`)
//!   3. `V072` Provider Breaking Drift (Error) vs `V073` Stale Mock Drift (Warning)
//!   4. `V074` Protocol Semantics (`ETag`/`If-None-Match` `304`, stale `If-Match` `412`, `Idempotency-Key`)
//!   5. `V075`–`V077` Lifecycle & Security (`ResourceAvailability`, `UseAfterFree`, `NegativeDataRejection`/`ST201`, `CrossTenantBola`/`IgnoredAuth`)
//!   6. `V078` Zero-LLM Segura Metamorphic Relations (`MR-Limit`, `MR-Filter-Soundness`, `MR-Pagination-Partition`, `MR-Read-Idempotence`)
//! - **Automatic Shrinking:** Minimizes failing sequences and payloads via [`crate::shrink`]
//!   into compact `self_verified` [`Counterexample`]s ready for `--export-repro`.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ferrimock::core::world::Binding;
use ferrimock::engine::har_diff::is_breaking_status_change;
use ferrimock::engine::{MockAction, MockMatcher, MockRegistry, SplitMix64};
use ferrimock::spec::infer::openapi::document::{
    Operation, OperationTable, ParamIn, Property, SchemaBook, SchemaKind, SchemaNode, Segment,
};
use ferrimock::spec::validate::ContractValidator;
use ferrimock::type_detector::{FieldType, TypeDetector, semantic};
use ferrimock::types::{MockDefinition, UrlPattern};
use http::header::{HeaderName, HeaderValue};
use http::{HeaderMap, Method, StatusCode};
use rustc_hash::{FxHashMap, FxHashSet};
use serde::{Deserialize, Serialize};
use serde_json::{Map as JsonMap, Value as JsonValue, json};

use crate::linearizability::{LinearizabilityConfig, run_concurrent_protocol_checks_with_context};
use crate::report::CheckReport;
use crate::schema_witness::{SchemaExpr, generate_witness};
use crate::sfa::Sfa;
use crate::shrink::{SymbolicStep, shrink_sequence_async, shrink_step_async};
use crate::verdict::{
    CheckCategory, CheckConfig, CheckFinding, ConcreteRequest, Counterexample, DiagnosticSeverity,
    FindingVerdict, TraceStep,
};

/// Operational safety mode for live differential verification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DiffMode {
    /// Read-only GET, contract, conditional-ETag, and metamorphic checks only (default).
    #[default]
    Safe,
    /// Full stateful CRUD fuzzing, negative-data testing, BOLA checks, and LIFO cleanup.
    Sandbox,
}

/// Configuration for [`check_against_live`].
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DifferentialConfig {
    /// Base URL of the live server under test (e.g. `http://127.0.0.1:8080`).
    pub target_url: String,
    /// Safety mode (`Safe` = read-only, `Sandbox` = full stateful CRUD + LIFO cleanup).
    pub mode: DiffMode,
    /// Primary tenant/user `Authorization` header value (e.g. `Bearer token-a`).
    pub auth_a: Option<String>,
    /// Secondary tenant/user `Authorization` header value for cross-tenant BOLA checks.
    pub auth_b: Option<String>,
    /// Maximum stateful fuzz sequences to run in `Sandbox` mode.
    pub max_sequences: usize,
    /// Maximum steps per stateful sequence.
    pub max_depth: usize,
    /// When `true`, shrink failing sequences and payloads via `ddmin`.
    pub shrink: bool,
    /// Deterministic PRNG seed for fuzz sequence generation.
    pub seed: u64,
    /// Optional concurrency level (`> 1`) to also run active linearizability checks.
    pub concurrency: Option<usize>,
    /// Per-HTTP-request timeout in milliseconds.
    pub timeout_ms: u64,
}

impl Default for DifferentialConfig {
    fn default() -> Self {
        Self {
            target_url: String::new(),
            mode: DiffMode::Safe,
            auth_a: None,
            auth_b: None,
            max_sequences: 16,
            max_depth: 6,
            shrink: true,
            seed: 0x5EED_CAFE_u64,
            concurrency: None,
            timeout_ms: 5_000,
        }
    }
}

// ============================================================================
// Endpoint & Operation Discovery
// ============================================================================

#[derive(Clone)]
struct DiscoveredOp {
    method: Method,
    path_template: String,
    operation: Option<Operation>,
    table: Option<Arc<OperationTable>>,
    validator: Option<Arc<ContractValidator>>,
    param_names: Vec<String>,
    query_params: Vec<String>,
}

impl DiscoveredOp {
    fn has_path_params(&self) -> bool {
        !self.param_names.is_empty()
    }

    fn label(&self) -> String {
        format!("{} {}", self.method, self.path_template)
    }

    /// Parent collection path if this operation addresses an item (e.g. `/items/{id}` -> `/items`).
    fn parent_collection(&self) -> Option<String> {
        let trimmed = self.path_template.trim_end_matches('/');
        let (parent, last) = trimmed.rsplit_once('/')?;
        if (last.starts_with('{') && last.ends_with('}')) || last.starts_with(':') {
            Some(if parent.is_empty() {
                "/".to_string()
            } else {
                parent.to_string()
            })
        } else {
            None
        }
    }

    /// Name of the final path parameter if this operation addresses an item.
    fn trailing_param(&self) -> Option<String> {
        let trimmed = self.path_template.trim_end_matches('/');
        let (_, last) = trimmed.rsplit_once('/')?;
        if let Some(inner) = last.strip_prefix('{').and_then(|s| s.strip_suffix('}')) {
            Some(inner.to_string())
        } else {
            last.strip_prefix(':').map(str::to_string)
        }
    }
}

#[derive(Clone)]
struct CrudResourceGroup {
    collection_path: String,
    list_op: Option<DiscoveredOp>,
    create_op: Option<DiscoveredOp>,
    get_op: Option<DiscoveredOp>,
    update_op: Option<DiscoveredOp>,
    delete_op: Option<DiscoveredOp>,
    id_param_name: String,
}

fn discover_operations(
    registry: &MockRegistry,
    openapi_tables: &[Arc<OperationTable>],
) -> Vec<DiscoveredOp> {
    let mut all_tables: Vec<Arc<OperationTable>> = openapi_tables.to_vec();
    for loaded in registry.world().schemas() {
        if let Binding::OpenApi(table) = loaded.binding
            && !all_tables.iter().any(|t| Arc::ptr_eq(t, &table))
        {
            all_tables.push(table);
        }
    }

    let mut ops: Vec<DiscoveredOp> = Vec::new();
    let mut seen: FxHashSet<(String, String)> = FxHashSet::default();

    for table in &all_tables {
        let validator = Arc::new(ContractValidator::new(Arc::clone(table)));
        for op in &table.operations {
            let path = normalize_path(op.path.as_str());
            let key = (op.method.as_str().to_string(), path.clone());
            if !seen.insert(key) {
                continue;
            }
            let param_names: Vec<String> = op
                .segments
                .iter()
                .filter_map(|seg| match seg {
                    Segment::Param(name) => Some(name.to_string()),
                    Segment::Literal(_) => None,
                })
                .collect();
            let query_params: Vec<String> = op
                .parameters
                .iter()
                .filter(|p| p.location == ParamIn::Query)
                .map(|p| p.name.to_string())
                .collect();

            ops.push(DiscoveredOp {
                method: op.method.clone(),
                path_template: path,
                operation: Some(op.clone()),
                table: Some(Arc::clone(table)),
                validator: Some(Arc::clone(&validator)),
                param_names,
                query_params,
            });
        }
    }

    // Supplement with static/template mocks registered directly in `MockRegistry`.
    for mock in registry.get_enabled_mocks() {
        collect_mock_endpoints(&mock, &mut seen, &mut ops);
    }

    ops
}

fn collect_mock_endpoints(
    mock: &MockDefinition,
    seen: &mut FxHashSet<(String, String)>,
    ops: &mut Vec<DiscoveredOp>,
) {
    let methods: Vec<Method> = if mock.request.methods.is_empty() {
        vec![Method::GET]
    } else {
        mock.request.methods.iter().cloned().collect()
    };

    for pattern in &mock.request.url_patterns {
        let sample_path: Option<String> = match pattern {
            UrlPattern::Exact(s) => Some(s.clone()),
            UrlPattern::Prefix(p) if !p.is_empty() => Some(p.clone()),
            UrlPattern::Regex(re) => Sfa::from_regex(re.as_str(), 4_096)
                .ok()
                .and_then(|sfa| sfa.shortest_witness())
                .filter(|w| !w.is_empty()),
            _ => None,
        };
        let Some(raw_path) = sample_path else {
            continue;
        };
        let without_query = raw_path.split('?').next().unwrap_or(raw_path.as_str());
        let path = normalize_path(without_query);
        let param_names = extract_template_vars(&path);

        for method in &methods {
            let key = (method.as_str().to_string(), path.clone());
            if !seen.insert(key) {
                continue;
            }
            ops.push(DiscoveredOp {
                method: method.clone(),
                path_template: path.clone(),
                operation: None,
                table: None,
                validator: None,
                param_names: param_names.clone(),
                query_params: Vec::new(),
            });
        }
    }
}

fn group_crud_resources(ops: &[DiscoveredOp]) -> Vec<CrudResourceGroup> {
    let mut by_collection: BTreeMap<String, CrudResourceGroup> = BTreeMap::new();

    for op in ops {
        if let Some(parent) = op.parent_collection() {
            let param_name = op.trailing_param().unwrap_or_else(|| "id".to_string());
            let group = by_collection
                .entry(parent.clone())
                .or_insert_with(|| CrudResourceGroup {
                    collection_path: parent,
                    list_op: None,
                    create_op: None,
                    get_op: None,
                    update_op: None,
                    delete_op: None,
                    id_param_name: param_name.clone(),
                });
            if group.id_param_name.is_empty() || group.id_param_name == "id" {
                group.id_param_name = param_name;
            }
            match op.method {
                Method::GET if group.get_op.is_none() => group.get_op = Some(op.clone()),
                Method::PUT | Method::PATCH if group.update_op.is_none() => {
                    group.update_op = Some(op.clone());
                }
                Method::DELETE if group.delete_op.is_none() => group.delete_op = Some(op.clone()),
                _ => {}
            }
        } else {
            // Support both top-level collections (`/items`) AND nested collections
            // (`/orgs/{orgId}/projects`, `/users/{userId}/orders`)!
            let col = op.path_template.clone();
            let group = by_collection
                .entry(col.clone())
                .or_insert_with(|| CrudResourceGroup {
                    collection_path: col,
                    list_op: None,
                    create_op: None,
                    get_op: None,
                    update_op: None,
                    delete_op: None,
                    id_param_name: "id".to_string(),
                });
            match op.method {
                Method::GET if group.list_op.is_none() => group.list_op = Some(op.clone()),
                Method::POST if group.create_op.is_none() => group.create_op = Some(op.clone()),
                _ => {}
            }
        }
    }

    // Order parents (shallower segment count) before nested children so parent IDs can be discovered first.
    let mut groups: Vec<CrudResourceGroup> = by_collection.into_values().collect();
    groups.sort_by_key(|g| {
        (
            g.collection_path
                .split('/')
                .filter(|s| !s.is_empty())
                .count(),
            g.collection_path.clone(),
        )
    });
    groups
}

fn synthesize_param_value(op: &DiscoveredOp, param_name: &str, max_states: usize) -> String {
    if let (Some(operation), Some(table)) = (&op.operation, &op.table)
        && let Some(param) = operation.parameter(param_name)
        && let Some(ref sref) = param.schema
    {
        if let Some(node) = table.schemas.resolve(sref) {
            if let Some(ex) = node.examples.first() {
                if let Some(s) = ex.as_str()
                    && !s.is_empty()
                    && !s.contains('/')
                {
                    return s.to_string();
                }
                if ex.is_number() {
                    return ex.to_string();
                }
            }
            if node.format.as_deref() == Some("uuid") {
                return "00000000-0000-4000-8000-000000000001".to_string();
            }
        }
        if let Ok(expr) = SchemaExpr::from_schema_ref(sref, &table.schemas)
            && let Ok(Some(w)) = generate_witness(&expr, max_states.min(4_096))
        {
            match w {
                JsonValue::String(s) if !s.is_empty() && !s.contains('/') => return s,
                JsonValue::Number(n) => return n.to_string(),
                _ => {}
            }
        }
    }
    let lower = param_name.to_ascii_lowercase();
    if lower.contains("uuid") {
        "00000000-0000-4000-8000-000000000001".to_string()
    } else if lower == "id" || lower.ends_with("_id") || lower.ends_with("id") {
        format!(
            "{}-1",
            lower
                .trim_end_matches("_id")
                .trim_end_matches("id")
                .trim_end_matches('_')
        )
        .trim_start_matches('-')
        .to_string()
    } else {
        "1".to_string()
    }
}

fn build_parent_param_env(
    op: &DiscoveredOp,
    known_ids: &FxHashMap<String, String>,
    max_states: usize,
    exclude_trailing: bool,
) -> FxHashMap<String, String> {
    let trailing = exclude_trailing.then(|| op.trailing_param()).flatten();
    let mut env = FxHashMap::default();
    for pname in &op.param_names {
        if trailing.as_deref() == Some(pname.as_str()) {
            continue;
        }
        let lower = pname.to_ascii_lowercase();
        let val = known_ids
            .get(pname)
            .or_else(|| known_ids.get(&lower))
            .cloned()
            .unwrap_or_else(|| synthesize_param_value(op, pname, max_states));
        env.insert(pname.clone(), val);
    }
    env
}

fn record_discovered_resource_id(
    collection_path: &str,
    id: &str,
    known_ids: &mut FxHashMap<String, String>,
) {
    // For `/orgs` -> record `orgId`, `org_id`, `orgs_id`, etc.
    if let Some(last_lit) = collection_path
        .split('/')
        .rev()
        .find(|s| !s.is_empty() && !s.starts_with('{') && !s.starts_with(':'))
    {
        let lower = last_lit.to_ascii_lowercase();
        let singular = lower.strip_suffix('s').unwrap_or(&lower);
        known_ids
            .entry(format!("{singular}id"))
            .or_insert_with(|| id.to_string());
        known_ids
            .entry(format!("{singular}_id"))
            .or_insert_with(|| id.to_string());
        known_ids
            .entry(format!("{lower}_id"))
            .or_insert_with(|| id.to_string());
    }
}

fn normalize_path(path: &str) -> String {
    if path.starts_with('/') {
        path.to_string()
    } else {
        format!("/{path}")
    }
}

fn extract_template_vars(template: &str) -> Vec<String> {
    let mut vars = Vec::new();
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        let Some(after) = rest.get(open + 1..) else {
            break;
        };
        if let Some(close) = after.find('}') {
            if let Some(name) = after.get(..close)
                && !name.is_empty()
            {
                vars.push(name.to_string());
            }
            rest = after.get(close + 1..).unwrap_or("");
        } else {
            break;
        }
    }
    vars
}

// ============================================================================
// Captured HTTP Exchange & Dual Executor (theta_M != theta_S)
// ============================================================================

#[derive(Debug, Clone)]
struct HttpObservation {
    status: u16,
    headers: BTreeMap<String, String>,
    body: Vec<u8>,
    json: Option<JsonValue>,
    content_type: Option<String>,
    transport_error: Option<String>,
}

impl HttpObservation {
    fn etag(&self) -> Option<&str> {
        self.headers.get("etag").map(String::as_str)
    }

    fn location(&self) -> Option<&str> {
        self.headers.get("location").map(String::as_str)
    }

    fn extracted_id(&self) -> Option<String> {
        if let Some(ref j) = self.json
            && let Some(id) = extract_id_from_json(j)
        {
            return Some(id);
        }
        if let Some(loc) = self.location()
            && let Some(seg) = loc.trim_end_matches('/').rsplit('/').next()
            && !seg.is_empty()
        {
            return Some(seg.to_string());
        }
        None
    }
}

/// LIFO cleanup stack tracking resources created on the live target in `Sandbox` mode.
#[derive(Default)]
struct LifoCleanupStack {
    entries: Vec<(String, Option<String>)>,
}

impl LifoCleanupStack {
    fn push(&mut self, delete_url: String, auth: Option<String>) {
        self.entries.push((delete_url, auth));
    }

    async fn drain(&mut self, client: &reqwest::Client) {
        while let Some((url, auth)) = self.entries.pop() {
            let mut req = client.delete(&url);
            if let Some(ref token) = auth {
                req = req.header(http::header::AUTHORIZATION, token);
            }
            let _ = req.send().await;
        }
    }
}

fn substitute_template(template: &str, env: &FxHashMap<String, String>) -> String {
    let mut out = template.to_string();
    for (k, v) in env {
        let brace = format!("{{{k}}}");
        if out.contains(&brace) {
            out = out.replace(&brace, v);
        }
        let colon = format!(":{k}");
        if out.contains(&colon) {
            out = out.replace(&colon, v);
        }
    }
    out
}

fn build_concrete_request(
    step: &SymbolicStep,
    env: &FxHashMap<String, String>,
    auth_override: Option<&str>,
) -> ConcreteRequest {
    let path = substitute_template(&step.path_template, env);
    let url = if step.query.is_empty() {
        path
    } else {
        let qs: Vec<String> = step
            .query
            .iter()
            .map(|(k, v)| {
                let sv = substitute_template(v, env);
                format!("{}={}", urlencoding::encode(k), urlencoding::encode(&sv))
            })
            .collect();
        format!("{path}?{}", qs.join("&"))
    };

    let mut headers: Vec<(String, String)> = step
        .headers
        .iter()
        .map(|(k, v)| (k.clone(), substitute_template(v, env)))
        .collect();

    if let Some(auth) = auth_override
        && !headers
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("authorization"))
    {
        headers.push(("authorization".to_string(), auth.to_string()));
    }

    let body = step
        .body
        .as_ref()
        .map(|b| serde_json::to_string(b).unwrap_or_default());

    if body.is_some()
        && !headers
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("content-type"))
    {
        headers.push(("content-type".to_string(), "application/json".to_string()));
    }

    ConcreteRequest {
        method: step.method.clone(),
        url,
        host: None,
        headers,
        body,
    }
}

async fn execute_live_request(
    client: &reqwest::Client,
    base_url: &str,
    req: &ConcreteRequest,
) -> HttpObservation {
    let full_url = req.full_url(Some(base_url));
    let Ok(method) = reqwest::Method::from_bytes(req.method.as_bytes()) else {
        return HttpObservation {
            status: 0,
            headers: BTreeMap::new(),
            body: Vec::new(),
            json: None,
            content_type: None,
            transport_error: Some(format!("invalid HTTP method `{}`", req.method)),
        };
    };

    let mut builder = client.request(method, &full_url);
    for (k, v) in &req.headers {
        builder = builder.header(k.as_str(), v.as_str());
    }
    if let Some(ref body) = req.body {
        builder = builder.body(body.clone());
    }

    match builder.send().await {
        Ok(resp) => {
            let status = resp.status().as_u16();
            let mut headers = BTreeMap::new();
            for (k, v) in resp.headers() {
                if let Ok(vs) = v.to_str() {
                    headers.insert(k.as_str().to_ascii_lowercase(), vs.to_string());
                }
            }
            let content_type = headers.get("content-type").cloned();
            let body = resp.bytes().await.map_or_default(|b| b.to_vec());
            let json = serde_json::from_slice::<JsonValue>(&body).ok();
            HttpObservation {
                status,
                headers,
                body,
                json,
                content_type,
                transport_error: None,
            }
        }
        Err(err) => HttpObservation {
            status: 0,
            headers: BTreeMap::new(),
            body: Vec::new(),
            json: None,
            content_type: None,
            transport_error: Some(err.to_string()),
        },
    }
}

async fn execute_mock_request(
    matcher: &MockMatcher,
    req: &ConcreteRequest,
) -> Option<HttpObservation> {
    let method = req.http_method()?;
    let (path, query) = req.path_and_query();
    let mut header_map = HeaderMap::new();
    for (k, v) in &req.headers {
        if let (Ok(hn), Ok(hv)) = (
            HeaderName::from_bytes(k.as_bytes()),
            HeaderValue::from_str(v),
        ) {
            header_map.append(hn, hv);
        }
    }
    let body_bytes = req.body.as_deref().map(str::as_bytes);
    let action = matcher
        .try_match_parts(&method, path, query, &header_map, body_bytes)
        .await?;

    match action {
        MockAction::FullMock(resp) => {
            let status = resp.status().as_u16();
            let mut headers = BTreeMap::new();
            for (k, v) in resp.headers() {
                if let Ok(vs) = v.to_str() {
                    headers.insert(k.as_str().to_ascii_lowercase(), vs.to_string());
                }
            }
            let content_type = headers.get("content-type").cloned();
            let body = resp.into_body().to_vec();
            let json = serde_json::from_slice::<JsonValue>(&body).ok();
            Some(HttpObservation {
                status,
                headers,
                body,
                json,
                content_type,
                transport_error: None,
            })
        }
        _ => None,
    }
}

fn bind_produced_vars(
    step: &SymbolicStep,
    obs: &HttpObservation,
    env: &mut FxHashMap<String, String>,
) {
    if step.produces.is_empty() {
        return;
    }
    for var in &step.produces {
        if var.eq_ignore_ascii_case("etag") {
            if let Some(et) = obs.etag() {
                env.insert(var.clone(), et.to_string());
            }
            continue;
        }
        if let Some(ref j) = obs.json
            && let Some(val) = j.get(var.as_str())
        {
            if let Some(s) = val.as_str() {
                env.insert(var.clone(), s.to_string());
                continue;
            }
            if val.is_number() {
                env.insert(var.clone(), val.to_string());
                continue;
            }
        }
        if let Some(id) = obs.extracted_id() {
            env.insert(var.clone(), id);
        }
    }
}

// ============================================================================
// Tier 3: Bidirectional Structural Refinement Diff (Modulo Volatile Fields)
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DriftKind {
    Breaking,
    StaleSchema,
    ValueDrift,
}

#[derive(Debug, Clone)]
struct StructuralDrift {
    pointer: String,
    kind: DriftKind,
    detail: String,
}

fn diff_mock_vs_live_json(
    pointer: &str,
    field_name: &str,
    mock_val: &JsonValue,
    live_val: &JsonValue,
    detector: &TypeDetector,
    bound_ids: &FxHashSet<String>,
    out: &mut Vec<StructuralDrift>,
) {
    if mock_val == live_val {
        return;
    }

    match (mock_val, live_val) {
        (JsonValue::Null, _) => {
            out.push(StructuralDrift {
                pointer: display_ptr(pointer),
                kind: DriftKind::StaleSchema,
                detail: format!(
                    "field `{}` is null in mock but non-null ({}) in live response",
                    display_ptr(pointer),
                    json_type_name(live_val)
                ),
            });
        }
        (_, JsonValue::Null) => {
            out.push(StructuralDrift {
                pointer: display_ptr(pointer),
                kind: DriftKind::Breaking,
                detail: format!(
                    "field `{}` was {} in mock but became null in live response",
                    display_ptr(pointer),
                    json_type_name(mock_val)
                ),
            });
        }
        (JsonValue::Object(m_obj), JsonValue::Object(l_obj)) => {
            let all_keys: BTreeSet<&String> = m_obj.keys().chain(l_obj.keys()).collect();
            for key in all_keys {
                let child_ptr = format!("{pointer}/{}", escape_ptr(key));
                match (m_obj.get(key), l_obj.get(key)) {
                    (Some(_), None) => {
                        out.push(StructuralDrift {
                            pointer: child_ptr.clone(),
                            kind: DriftKind::Breaking,
                            detail: format!(
                                "provider removed field `{child_ptr}` present in mock response"
                            ),
                        });
                    }
                    (None, Some(_)) => {
                        out.push(StructuralDrift {
                            pointer: child_ptr.clone(),
                            kind: DriftKind::StaleSchema,
                            detail: format!(
                                "live response added field `{child_ptr}` missing from mock"
                            ),
                        });
                    }
                    (Some(mv), Some(lv)) => {
                        diff_mock_vs_live_json(&child_ptr, key, mv, lv, detector, bound_ids, out);
                    }
                    (None, None) => {}
                }
            }
        }
        (JsonValue::Array(m_arr), JsonValue::Array(l_arr)) => {
            // Inspect up to 5 representative elements to catch schema/type drift
            // occurring past element `[0]` while tolerating differing list lengths.
            if let Some(m_fallback) = m_arr.first() {
                let sample_count = l_arr.len().min(5);
                for (idx, l_elem) in l_arr.iter().take(sample_count).enumerate() {
                    let m_elem = m_arr.get(idx).unwrap_or(m_fallback);
                    let child_ptr = format!("{pointer}/{idx}");
                    diff_mock_vs_live_json(
                        &child_ptr, field_name, m_elem, l_elem, detector, bound_ids, out,
                    );
                }
            }
        }
        (JsonValue::String(_), JsonValue::String(_))
        | (JsonValue::Number(_), JsonValue::Number(_))
        | (JsonValue::Bool(_), JsonValue::Bool(_)) => {
            // Suppress genuinely volatile fields (bound IDs, UUIDs, ISO-8601 timestamps,
            // etags, request_ids, etc.); surface non-volatile primitive value drift!
            if is_volatile_same_kind(detector, field_name, mock_val, live_val, bound_ids) {
                return;
            }
            out.push(StructuralDrift {
                pointer: display_ptr(pointer),
                kind: DriftKind::ValueDrift,
                detail: format!(
                    "non-volatile value drift at `{}`: mock={} vs live={}",
                    display_ptr(pointer),
                    mock_val,
                    live_val
                ),
            });
        }
        _ => {
            out.push(StructuralDrift {
                pointer: display_ptr(pointer),
                kind: DriftKind::Breaking,
                detail: format!(
                    "provider changed type at `{}` from `{}` (mock) to `{}` (live)",
                    display_ptr(pointer),
                    json_type_name(mock_val),
                    json_type_name(live_val)
                ),
            });
        }
    }
}

fn is_volatile_field_name(field_name: &str) -> bool {
    let lower = field_name.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "id" | "_id"
            | "uuid"
            | "guid"
            | "created_at"
            | "createdat"
            | "updated_at"
            | "updatedat"
            | "deleted_at"
            | "deletedat"
            | "timestamp"
            | "etag"
            | "request_id"
            | "requestid"
            | "trace_id"
            | "traceid"
            | "correlation_id"
            | "correlationid"
            | "nonce"
            | "expires_at"
            | "expiresat"
    ) || semantic::matches_field_name(field_name, "id")
        || semantic::ends_with_field_pattern(field_name, "id")
}

fn is_volatile_value(val: &JsonValue, bound_ids: &FxHashSet<String>) -> bool {
    match val {
        JsonValue::String(s) => {
            let trimmed = s.trim();
            if bound_ids.contains(trimmed) {
                return true;
            }
            if uuid::Uuid::parse_str(trimmed).is_ok() {
                return true;
            }
            if trimmed.len() >= 19 && trimmed.parse::<jiff::Timestamp>().is_ok() {
                return true;
            }
            false
        }
        JsonValue::Number(n) => bound_ids.contains(&n.to_string()),
        _ => false,
    }
}

fn is_volatile_same_kind(
    detector: &TypeDetector,
    field_name: &str,
    left: &JsonValue,
    right: &JsonValue,
    bound_ids: &FxHashSet<String>,
) -> bool {
    if json_type_name(left) != json_type_name(right) {
        return false;
    }
    if is_volatile_field_name(field_name) {
        return true;
    }
    if is_volatile_value(left, bound_ids) || is_volatile_value(right, bound_ids) {
        return true;
    }
    let (ft, _) = detector.detect_type(field_name, &[left, right]);
    matches!(
        ft,
        FieldType::Uuid
            | FieldType::Timestamp { .. }
            | FieldType::UnixTimestamp
            | FieldType::MillisecondTimestamp
            | FieldType::MicrosecondTimestamp
            | FieldType::Token
            | FieldType::ETag
            | FieldType::NumericStringId
    )
}

fn json_type_name(v: &JsonValue) -> &'static str {
    match v {
        JsonValue::Null => "null",
        JsonValue::Bool(_) => "boolean",
        JsonValue::Number(_) => "number",
        JsonValue::String(_) => "string",
        JsonValue::Array(_) => "array",
        JsonValue::Object(_) => "object",
    }
}

fn escape_ptr(token: &str) -> String {
    token.replace('~', "~0").replace('/', "~1")
}

fn display_ptr(ptr: &str) -> String {
    if ptr.is_empty() {
        "/".to_string()
    } else {
        ptr.to_string()
    }
}

// ============================================================================
// Payload Synthesizers (Valid + Negative / ST201)
// ============================================================================

fn synthesize_valid_payload(op: &DiscoveredOp, max_states: usize, seed: u64) -> JsonValue {
    if let (Some(operation), Some(table)) = (&op.operation, &op.table) {
        let schema_ref = operation
            .request_content_types
            .iter()
            .find_map(|m| m.schema.as_ref())
            .or(operation.request_body.as_ref());
        if let Some(sref) = schema_ref
            && let Ok(expr) = SchemaExpr::from_schema_ref(sref, &table.schemas)
            && let Ok(Some(witness)) = generate_witness(&expr, max_states)
        {
            return witness;
        }
    }
    json!({
        "name": format!("ferrimock-probe-{:x}", seed & 0xffff),
        "value": "probe"
    })
}

fn collect_merged_schema_properties(
    node: &SchemaNode,
    book: &SchemaBook,
    depth: usize,
    props_out: &mut Vec<Property>,
    required_out: &mut Vec<String>,
    seen_props: &mut FxHashSet<String>,
    seen_req: &mut FxHashSet<String>,
) {
    if depth > 8 {
        return;
    }
    for prop in &node.properties {
        if prop.required && seen_req.insert(prop.name.to_string()) {
            required_out.push(prop.name.to_string());
        }
        if seen_props.insert(prop.name.to_string()) {
            props_out.push(prop.clone());
        }
    }
    if let Some(ref val) = node.validation {
        for req in &val.required {
            if seen_req.insert(req.to_string()) {
                required_out.push(req.to_string());
            }
        }
    }
    for branch in &node.all_of {
        if let Some(resolved) = book.resolve(branch) {
            collect_merged_schema_properties(
                &resolved,
                book,
                depth + 1,
                props_out,
                required_out,
                seen_props,
                seen_req,
            );
        }
    }
}

/// Synthesize negative/invalid payloads (missing required fields across `allOf`
/// up to 4 required fields, wrong primitive types, and `oneOf`/`anyOf` mismatch
/// payloads) for `NegativeDataRejection` (`ST201` / `V076`).
fn synthesize_negative_payloads(op: &DiscoveredOp, valid: &JsonValue) -> Vec<(String, JsonValue)> {
    let mut negatives = Vec::new();
    let (Some(operation), Some(table)) = (&op.operation, &op.table) else {
        return negatives;
    };
    let Some(schema_ref) = operation
        .request_content_types
        .iter()
        .find_map(|m| m.schema.as_ref())
        .or(operation.request_body.as_ref())
    else {
        return negatives;
    };

    let Some(node) = table.schemas.resolve(schema_ref) else {
        return negatives;
    };

    // Merge properties and required fields across `allOf` branches.
    let mut merged_props = Vec::new();
    let mut merged_required = Vec::new();
    let mut seen_props = FxHashSet::default();
    let mut seen_req = FxHashSet::default();
    collect_merged_schema_properties(
        &node,
        &table.schemas,
        0,
        &mut merged_props,
        &mut merged_required,
        &mut seen_props,
        &mut seen_req,
    );

    // 1. Missing required fields (iterate over up to 4 required properties).
    if let Some(base_obj) = valid.as_object() {
        for req_name in merged_required.iter().take(4) {
            let mut obj = base_obj.clone();
            obj.remove(req_name.as_str());
            negatives.push((
                format!("missing required field `{req_name}`"),
                JsonValue::Object(obj),
            ));
        }
    }

    // 2. Wrong JSON type for up to 4 typed properties.
    if let Some(base_obj) = valid.as_object() {
        for prop in merged_props.iter().take(4) {
            let prop_node = table.schemas.resolve(&prop.schema);
            let wrong_val = match prop_node.as_deref().and_then(|n| n.kind) {
                Some(SchemaKind::String) => json!(12345),
                Some(SchemaKind::Integer | SchemaKind::Number) => json!("not-a-number"),
                Some(SchemaKind::Boolean) => json!("not-a-bool"),
                Some(SchemaKind::Array) => json!({ "invalid": true }),
                Some(SchemaKind::Object) => json!("not-an-object"),
                _ => continue,
            };
            let mut obj = base_obj.clone();
            obj.insert(prop.name.to_string(), wrong_val);
            negatives.push((
                format!("wrong JSON type for field `{}`", prop.name),
                JsonValue::Object(obj),
            ));
        }
    }

    // 3. `oneOf` / `anyOf` mismatch payload (fails all union branches).
    let has_union = !node.one_of.is_empty()
        || node
            .validation
            .as_deref()
            .is_some_and(|v| !v.one_of.is_empty() || !v.any_of.is_empty());
    if has_union {
        let union_candidates = [
            json!({ "__ferrimock_union_mismatch__": true }),
            json!(987_654_321_i64),
            json!(false),
        ];
        if let Some(ref validator) = op.validator {
            for cand in union_candidates {
                let errs = validator.validate_value(
                    schema_ref,
                    &cand,
                    ferrimock::spec::validate::ValidationDirection::Request,
                );
                if !errs.is_empty() {
                    negatives.push(("oneOf/anyOf union mismatch".to_string(), cand));
                    break;
                }
            }
        } else {
            negatives.push((
                "oneOf/anyOf union mismatch".to_string(),
                json!({ "__ferrimock_union_mismatch__": true }),
            ));
        }
    }

    negatives
}

// ============================================================================
// Finding Accumulation & Tier 1 / Tier 2 / Tier 3 Evaluation
// ============================================================================

struct OracleCollector<'a> {
    cfg: &'a DifferentialConfig,
    detector: TypeDetector,
    findings: Vec<CheckFinding>,
    seen_keys: FxHashSet<(String, String, String)>,
    bounded_ok: usize,
    run_contract: bool,
    run_differential: bool,
}

impl<'a> OracleCollector<'a> {
    fn new(cfg: &'a DifferentialConfig, run_contract: bool, run_differential: bool) -> Self {
        Self {
            cfg,
            detector: TypeDetector::new(),
            findings: Vec::new(),
            seen_keys: FxHashSet::default(),
            bounded_ok: 0,
            run_contract,
            run_differential,
        }
    }

    fn push_unique(&mut self, dedup_detail: &str, finding: CheckFinding) {
        let key = (
            finding.code.clone(),
            finding.subject.clone(),
            dedup_detail.to_string(),
        );
        if self.seen_keys.insert(key) {
            self.findings.push(finding);
        }
    }

    /// Evaluate Tier 1 (Availability), Tier 2 (OpenAPI Contract), and Tier 3
    /// (Bidirectional Refinement: Provider Breaking Drift vs Stale Mock Drift)
    /// for one observed exchange.
    fn evaluate_exchange(
        &mut self,
        op: &DiscoveredOp,
        req: &ConcreteRequest,
        live: &HttpObservation,
        mock: Option<&HttpObservation>,
        bound_ids: &FxHashSet<String>,
    ) {
        let subject = op.label();

        // Tier 1: Availability (V070)
        if let Some(ref err) = live.transport_error {
            self.push_unique(
                "transport-error",
                CheckFinding {
                    code: "V070".to_string(),
                    rule: "live-availability".to_string(),
                    category: CheckCategory::Differential,
                    severity: DiagnosticSeverity::Error,
                    verdict: FindingVerdict::Violated,
                    subject,
                    message: format!("live request failed or timed out: {err}"),
                    location: Some(req.full_url(Some(&self.cfg.target_url))),
                    fix_hint: Some(
                        "Verify target server availability and timeout budget.".to_string(),
                    ),
                    counterexample: Some(Counterexample::single(
                        format!("transport error on {} {}", req.method, req.url),
                        req.clone(),
                        Some("HTTP 2xx/3xx/4xx response".to_string()),
                        Some(err.clone()),
                        true,
                    )),
                },
            );
            return;
        }

        if live.status >= 500 {
            self.push_unique(
                &format!("5xx-{}", live.status),
                CheckFinding {
                    code: "V070".to_string(),
                    rule: "live-availability".to_string(),
                    category: CheckCategory::Differential,
                    severity: DiagnosticSeverity::Error,
                    verdict: FindingVerdict::Violated,
                    subject,
                    message: format!("live server returned HTTP {}", live.status),
                    location: Some(req.full_url(Some(&self.cfg.target_url))),
                    fix_hint: Some(
                        "Investigate server-side 5xx error on this request.".to_string(),
                    ),
                    counterexample: Some(Counterexample::single(
                        format!("{} {} returned HTTP {}", req.method, req.url, live.status),
                        req.clone(),
                        Some("non-5xx HTTP response".to_string()),
                        Some(format!("HTTP {}", live.status)),
                        true,
                    )),
                },
            );
            return;
        }

        if std::str::from_utf8(&live.body).is_err()
            || (live
                .content_type
                .as_deref()
                .is_some_and(|ct| ct.to_ascii_lowercase().contains("json"))
                && !live.body.is_empty()
                && live.json.is_none())
        {
            self.push_unique(
                "malformed-json",
                CheckFinding {
                    code: "V070".to_string(),
                    rule: "live-availability".to_string(),
                    category: CheckCategory::Differential,
                    severity: DiagnosticSeverity::Error,
                    verdict: FindingVerdict::Violated,
                    subject: subject.clone(),
                    message:
                        "live response declared JSON content-type but returned invalid UTF-8/JSON"
                            .to_string(),
                    location: Some(req.full_url(Some(&self.cfg.target_url))),
                    fix_hint: Some(
                        "Ensure JSON endpoints always emit valid UTF-8 JSON.".to_string(),
                    ),
                    counterexample: Some(Counterexample::single(
                        format!("malformed JSON response on {} {}", req.method, req.url),
                        req.clone(),
                        Some("valid JSON body".to_string()),
                        Some("malformed JSON".to_string()),
                        true,
                    )),
                },
            );
        }

        // Tier 2: OpenAPI Contract Validation (V071)
        if self.run_contract
            && let (Some(validator), Some(operation)) = (&op.validator, &op.operation)
            && let Ok(status_code) = StatusCode::from_u16(live.status)
        {
            let violations = validator.validate_response(
                operation,
                status_code,
                live.content_type.as_deref(),
                &live.body,
            );
            if violations.is_empty() {
                self.bounded_ok += 1;
            } else {
                for v in violations {
                    self.push_unique(
                        &format!("{}:{}:{}", v.location.as_str(), v.pointer, v.keyword),
                        CheckFinding {
                            code: "V071".to_string(),
                            rule: "live-openapi-contract".to_string(),
                            category: CheckCategory::Differential,
                            severity: DiagnosticSeverity::Error,
                            verdict: FindingVerdict::Violated,
                            subject: subject.clone(),
                            message: format!(
                                "live response violated OpenAPI contract at `{}` [{}]: {}",
                                display_ptr(&v.pointer),
                                v.keyword,
                                v.message
                            ),
                            location: Some(req.full_url(Some(&self.cfg.target_url))),
                            fix_hint: Some(format!("Expected {}, got {}.", v.expected, v.actual)),
                            counterexample: Some(Counterexample::single(
                                format!(
                                    "OpenAPI contract violation on {} {} ({})",
                                    req.method, req.url, v.keyword
                                ),
                                req.clone(),
                                Some(v.expected),
                                Some(v.actual),
                                true,
                            )),
                        },
                    );
                }
            }
        }

        // Tier 3: Bidirectional Refinement — Provider Breaking Drift (V072) vs Stale Mock Drift (V073)
        if self.run_differential
            && let Some(mock_obs) = mock
        {
            if is_breaking_status_change(mock_obs.status, live.status) {
                self.push_unique(
                    &format!("status-{}-{}", mock_obs.status, live.status),
                    CheckFinding {
                        code: "V072".to_string(),
                        rule: "provider-breaking-drift".to_string(),
                        category: CheckCategory::Differential,
                        severity: DiagnosticSeverity::Error,
                        verdict: FindingVerdict::Violated,
                        subject: subject.clone(),
                        message: format!(
                            "provider breaking status drift: mock returned {} but live returned {}",
                            mock_obs.status, live.status
                        ),
                        location: Some(req.full_url(Some(&self.cfg.target_url))),
                        fix_hint: Some(
                            "Check whether the live endpoint regressed or requires updated auth/parameters."
                                .to_string(),
                        ),
                        counterexample: Some(Counterexample::single(
                            format!(
                                "status drift {} -> {} on {} {}",
                                mock_obs.status, live.status, req.method, req.url
                            ),
                            req.clone(),
                            Some(format!("HTTP {} (mock)", mock_obs.status)),
                            Some(format!("HTTP {} (live)", live.status)),
                            true,
                        )),
                    },
                );
            }

            if let (Some(mock_json), Some(live_json)) = (&mock_obs.json, &live.json)
                && (200..300).contains(&mock_obs.status)
                && (200..300).contains(&live.status)
            {
                let mut drifts = Vec::new();
                diff_mock_vs_live_json(
                    "",
                    "",
                    mock_json,
                    live_json,
                    &self.detector,
                    bound_ids,
                    &mut drifts,
                );
                if drifts.iter().all(|d| d.kind == DriftKind::ValueDrift) {
                    self.bounded_ok += 1;
                }
                for drift in drifts {
                    match drift.kind {
                        DriftKind::Breaking => {
                            self.push_unique(
                                &format!("breaking:{}", drift.pointer),
                                CheckFinding {
                                    code: "V072".to_string(),
                                    rule: "provider-breaking-drift".to_string(),
                                    category: CheckCategory::Differential,
                                    severity: DiagnosticSeverity::Error,
                                    verdict: FindingVerdict::Violated,
                                    subject: subject.clone(),
                                    message: drift.detail.clone(),
                                    location: Some(req.full_url(Some(&self.cfg.target_url))),
                                    fix_hint: Some(format!(
                                        "Restore field `{}` on the live provider or update the API contract.",
                                        drift.pointer
                                    )),
                                    counterexample: Some(Counterexample::single(
                                        format!(
                                            "provider breaking drift at `{}` on {} {}",
                                            drift.pointer, req.method, req.url
                                        ),
                                        req.clone(),
                                        Some(format!("field `{}` matching mock", drift.pointer)),
                                        Some(drift.detail),
                                        true,
                                    )),
                                },
                            );
                        }
                        DriftKind::StaleSchema => {
                            self.push_unique(
                                &format!("stale:{}", drift.pointer),
                                CheckFinding {
                                    code: "V073".to_string(),
                                    rule: "stale-mock-drift".to_string(),
                                    category: CheckCategory::Differential,
                                    severity: DiagnosticSeverity::Warning,
                                    verdict: FindingVerdict::Violated,
                                    subject: subject.clone(),
                                    message: drift.detail.clone(),
                                    location: Some(req.full_url(Some(&self.cfg.target_url))),
                                    fix_hint: Some(format!(
                                        "Update mock fixtures/schema to include `{}` returned by the live API.",
                                        drift.pointer
                                    )),
                                    counterexample: Some(Counterexample::single(
                                        format!(
                                            "stale mock drift at `{}` on {} {}",
                                            drift.pointer, req.method, req.url
                                        ),
                                        req.clone(),
                                        Some(format!("mock includes `{}`", drift.pointer)),
                                        Some(drift.detail),
                                        true,
                                    )),
                                },
                            );
                        }
                        DriftKind::ValueDrift => {
                            self.push_unique(
                                &format!("value-drift:{}", drift.pointer),
                                CheckFinding {
                                    code: "V079".to_string(),
                                    rule: "stale-mock-value-drift".to_string(),
                                    category: CheckCategory::Differential,
                                    severity: DiagnosticSeverity::Info,
                                    verdict: FindingVerdict::Violated,
                                    subject: subject.clone(),
                                    message: drift.detail.clone(),
                                    location: Some(req.full_url(Some(&self.cfg.target_url))),
                                    fix_hint: Some(format!(
                                        "Verify whether non-volatile constant drift at `{}` indicates stale mock fixture data.",
                                        drift.pointer
                                    )),
                                    counterexample: None,
                                },
                            );
                        }
                    }
                }
            }
        }
    }
}

// ============================================================================
// Tier 6: Zero-LLM Segura Metamorphic Relations (V078)
// ============================================================================

fn extract_list_items(body: &JsonValue) -> Option<&[JsonValue]> {
    if let Some(arr) = body.as_array() {
        return Some(arr.as_slice());
    }
    if let Some(obj) = body.as_object() {
        for key in ["items", "data", "results", "records", "entries", "nodes"] {
            if let Some(arr) = obj.get(key).and_then(JsonValue::as_array) {
                return Some(arr.as_slice());
            }
        }
        for val in obj.values() {
            if let Some(arr) = val.as_array() {
                return Some(arr.as_slice());
            }
        }
    }
    None
}

async fn run_metamorphic_relations(
    client: &reqwest::Client,
    op: &DiscoveredOp,
    baseline_req: &ConcreteRequest,
    baseline_obs: &HttpObservation,
    collector: &mut OracleCollector<'_>,
) {
    let subject = op.label();
    let Some(ref baseline_json) = baseline_obs.json else {
        return;
    };

    // MR-Read-Idempotence: consecutive identical GETs must agree in status and structural shape.
    let second_obs = execute_live_request(client, &collector.cfg.target_url, baseline_req).await;
    if second_obs.transport_error.is_none() {
        let status_mismatch = second_obs.status != baseline_obs.status;
        let shape_mismatch = match (&baseline_obs.json, &second_obs.json) {
            (Some(a), Some(b)) => {
                let mut drifts = Vec::new();
                diff_mock_vs_live_json(
                    "",
                    "",
                    a,
                    b,
                    &collector.detector,
                    &FxHashSet::default(),
                    &mut drifts,
                );
                drifts.iter().any(|d| d.kind == DriftKind::Breaking)
            }
            _ => false,
        };
        if status_mismatch || shape_mismatch {
            collector.push_unique(
                "mr-read-idempotence",
                CheckFinding {
                    code: "V078".to_string(),
                    rule: "metamorphic-read-idempotence".to_string(),
                    category: CheckCategory::Differential,
                    severity: DiagnosticSeverity::Error,
                    verdict: FindingVerdict::Violated,
                    subject: subject.clone(),
                    message: format!(
                        "MR-Read-Idempotence violated: consecutive GETs returned {} vs {}",
                        baseline_obs.status, second_obs.status
                    ),
                    location: Some(baseline_req.full_url(Some(&collector.cfg.target_url))),
                    fix_hint: Some(
                        "Ensure GET endpoints are side-effect free and return stable shapes."
                            .to_string(),
                    ),
                    counterexample: Some(Counterexample {
                        summary: format!("non-idempotent GET on {}", baseline_req.url),
                        steps: vec![
                            TraceStep {
                                request: baseline_req.clone(),
                                advance_clock_ms: None,
                                expected_note: Some(format!("HTTP {}", baseline_obs.status)),
                                actual_note: Some(format!("HTTP {}", baseline_obs.status)),
                            },
                            TraceStep {
                                request: baseline_req.clone(),
                                advance_clock_ms: None,
                                expected_note: Some(
                                    "same status and structure as first GET".to_string(),
                                ),
                                actual_note: Some(format!("HTTP {}", second_obs.status)),
                            },
                        ],
                        loop_start: None,
                        self_verified: true,
                        timeline_ascii: None,
                    }),
                },
            );
        } else {
            collector.bounded_ok += 1;
        }
    }

    let Some(baseline_items) = extract_list_items(baseline_json) else {
        return;
    };

    // MR-Limit: ONLY run when the OpenAPI operation explicitly declares a pagination limit param.
    // NEVER fire `?limit=2` at unpaginated endpoints!
    let limit_param = op
        .query_params
        .iter()
        .find(|p| {
            matches!(
                p.as_str(),
                "limit" | "per_page" | "page_size" | "pageSize" | "first" | "count" | "take"
            )
        })
        .map(String::as_str);

    if let Some(lp) = limit_param {
        let mut limit_req = baseline_req.clone();
        limit_req.url = append_query_param(&baseline_req.url, lp, "2");
        let limit_obs = execute_live_request(client, &collector.cfg.target_url, &limit_req).await;
        if limit_obs.transport_error.is_none()
            && (200..300).contains(&limit_obs.status)
            && let Some(ref lj) = limit_obs.json
            && let Some(limited_items) = extract_list_items(lj)
        {
            if limited_items.len() > 2 {
                collector.push_unique(
                    "mr-limit",
                    CheckFinding {
                        code: "V078".to_string(),
                        rule: "metamorphic-limit".to_string(),
                        category: CheckCategory::Differential,
                        severity: DiagnosticSeverity::Error,
                        verdict: FindingVerdict::Violated,
                        subject: subject.clone(),
                        message: format!(
                            "MR-Limit violated: requested `{lp}=2` but live server returned {} items",
                            limited_items.len()
                        ),
                        location: Some(limit_req.full_url(Some(&collector.cfg.target_url))),
                        fix_hint: Some(format!(
                            "Enforce upper bound `{lp}` on list query results."
                        )),
                        counterexample: Some(Counterexample::single(
                            format!("MR-Limit violated on {} {}", limit_req.method, limit_req.url),
                            limit_req.clone(),
                            Some("at most 2 items".to_string()),
                            Some(format!("{} items returned", limited_items.len())),
                            true,
                        )),
                    },
                );
            } else {
                collector.bounded_ok += 1;
            }

            // MR-Pagination-Partition: if offset or page parameter is declared, check page 1 & page 2 are disjoint.
            let page_param = op
                .query_params
                .iter()
                .find(|p| matches!(p.as_str(), "offset" | "page"));
            if let Some(pp) = page_param
                && baseline_items.len() >= 3
            {
                let (p1_val, p2_val) = if pp == "offset" {
                    ("0", "2")
                } else {
                    ("1", "2")
                };
                let mut req_p1 = baseline_req.clone();
                req_p1.url =
                    append_query_param(&append_query_param(&baseline_req.url, lp, "2"), pp, p1_val);
                let mut req_p2 = baseline_req.clone();
                req_p2.url =
                    append_query_param(&append_query_param(&baseline_req.url, lp, "2"), pp, p2_val);

                let obs1 = execute_live_request(client, &collector.cfg.target_url, &req_p1).await;
                let obs2 = execute_live_request(client, &collector.cfg.target_url, &req_p2).await;
                if let (Some(j1), Some(j2)) = (&obs1.json, &obs2.json)
                    && let (Some(i1), Some(i2)) = (extract_list_items(j1), extract_list_items(j2))
                {
                    let ids1: FxHashSet<String> =
                        i1.iter().filter_map(extract_id_from_json).collect();
                    let ids2: FxHashSet<String> =
                        i2.iter().filter_map(extract_id_from_json).collect();
                    if (!i1.is_empty() && ids1.is_empty()) || (!i2.is_empty() && ids2.is_empty()) {
                        // Never emit a vacuous bounded_ok when items lack an identifiable ID key!
                        collector.push_unique(
                            "mr-pagination-partition-unchecked",
                            CheckFinding {
                                code: "U078".to_string(),
                                rule: "metamorphic-pagination-partition".to_string(),
                                category: CheckCategory::Differential,
                                severity: DiagnosticSeverity::Info,
                                verdict: FindingVerdict::Unchecked,
                                subject: subject.clone(),
                                message: "MR-Pagination-Partition unchecked: paginated items have no identifiable ID key (`id`, `_id`, `uuid`, `key`)".to_string(),
                                location: Some(req_p2.full_url(Some(&collector.cfg.target_url))),
                                fix_hint: Some("Expose a stable item identifier key to verify disjoint pagination pages.".to_string()),
                                counterexample: None,
                            },
                        );
                    } else {
                        let overlap: Vec<&String> = ids1.intersection(&ids2).collect();
                        if overlap.is_empty() {
                            if !ids1.is_empty() && !ids2.is_empty() {
                                collector.bounded_ok += 1;
                            }
                        } else {
                            collector.push_unique(
                                "mr-pagination-partition",
                                CheckFinding {
                                    code: "V078".to_string(),
                                    rule: "metamorphic-pagination-partition".to_string(),
                                    category: CheckCategory::Differential,
                                    severity: DiagnosticSeverity::Error,
                                    verdict: FindingVerdict::Violated,
                                    subject: subject.clone(),
                                    message: format!(
                                        "MR-Pagination-Partition violated: page 1 and page 2 share {} duplicate item IDs ({overlap:?})",
                                        overlap.len()
                                    ),
                                    location: Some(req_p2.full_url(Some(&collector.cfg.target_url))),
                                    fix_hint: Some("Ensure pagination pages are strictly disjoint with deterministic ordering.".to_string()),
                                    counterexample: Some(Counterexample {
                                        summary: format!("overlapping pages on {}", op.path_template),
                                        steps: vec![
                                            TraceStep {
                                                request: req_p1,
                                                advance_clock_ms: None,
                                                expected_note: Some("page 1 items".to_string()),
                                                actual_note: Some(format!("{} items", ids1.len())),
                                            },
                                            TraceStep {
                                                request: req_p2,
                                                advance_clock_ms: None,
                                                expected_note: Some("disjoint page 2 items".to_string()),
                                                actual_note: Some(format!("overlap: {overlap:?}")),
                                            },
                                        ],
                                        loop_start: None,
                                        self_verified: true,
                                        timeline_ascii: None,
                                    }),
                                },
                            );
                        }
                    }
                }
            }
        }
    }

    // MR-Filter-Soundness: for any declared non-pagination query param matching a field on baseline items,
    // verify `?field=val` returns <= baseline count and every returned item satisfies `item[field] == val`.
    for param in &op.query_params {
        if matches!(
            param.as_str(),
            "limit"
                | "per_page"
                | "page_size"
                | "pageSize"
                | "first"
                | "count"
                | "take"
                | "offset"
                | "page"
                | "cursor"
                | "sort"
                | "sort_by"
        ) {
            continue;
        }
        let sample_val = baseline_items
            .iter()
            .filter_map(|it| it.as_object()?.get(param.as_str()))
            .find_map(|v| match v {
                JsonValue::String(s) => Some(s.clone()),
                JsonValue::Number(n) => Some(n.to_string()),
                JsonValue::Bool(b) => Some(b.to_string()),
                _ => None,
            });
        let Some(filter_val) = sample_val else {
            continue;
        };

        let mut filter_req = baseline_req.clone();
        filter_req.url = append_query_param(&baseline_req.url, param, &filter_val);
        let filter_obs = execute_live_request(client, &collector.cfg.target_url, &filter_req).await;
        if filter_obs.transport_error.is_none()
            && (200..300).contains(&filter_obs.status)
            && let Some(ref fj) = filter_obs.json
            && let Some(filtered_items) = extract_list_items(fj)
        {
            let count_violated = filtered_items.len() > baseline_items.len();
            let pred_violated = filtered_items.iter().any(|it| {
                it.as_object()
                    .and_then(|o| o.get(param.as_str()))
                    .is_some_and(|v| json_scalar_str(v).as_deref() != Some(filter_val.as_str()))
            });
            if count_violated || pred_violated {
                collector.push_unique(
                    &format!("mr-filter:{param}"),
                    CheckFinding {
                        code: "V078".to_string(),
                        rule: "metamorphic-filter-soundness".to_string(),
                        category: CheckCategory::Differential,
                        severity: DiagnosticSeverity::Error,
                        verdict: FindingVerdict::Violated,
                        subject: subject.clone(),
                        message: format!(
                            "MR-Filter-Soundness violated for `{param}={filter_val}`: returned {} items (baseline {}) with non-matching entries",
                            filtered_items.len(),
                            baseline_items.len()
                        ),
                        location: Some(filter_req.full_url(Some(&collector.cfg.target_url))),
                        fix_hint: Some(format!("Apply filter predicate `{param}` accurately on list results.")),
                        counterexample: Some(Counterexample::single(
                            format!("MR-Filter violated for `{param}={filter_val}`"),
                            filter_req,
                            Some(format!("subset where `{param}` == `{filter_val}`")),
                            Some(format!("{} items with mismatch", filtered_items.len())),
                            true,
                        )),
                    },
                );
            } else {
                collector.bounded_ok += 1;
            }
        }
    }
}

fn append_query_param(url: &str, key: &str, val: &str) -> String {
    let sep = if url.contains('?') { '&' } else { '?' };
    format!(
        "{url}{sep}{}={}",
        urlencoding::encode(key),
        urlencoding::encode(val)
    )
}

fn json_scalar_str(v: &JsonValue) -> Option<String> {
    match v {
        JsonValue::String(s) => Some(s.clone()),
        JsonValue::Number(n) => Some(n.to_string()),
        JsonValue::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

fn extract_id_from_json(value: &JsonValue) -> Option<String> {
    let obj = value.as_object()?;
    for key in ["id", "_id", "uuid", "key"] {
        if let Some(v) = obj.get(key) {
            if let Some(s) = v.as_str() {
                return Some(s.to_string());
            }
            if v.is_number() {
                return Some(v.to_string());
            }
        }
    }
    if let Some(data) = obj.get("data").and_then(JsonValue::as_object) {
        for key in ["id", "_id", "uuid", "key"] {
            if let Some(v) = data.get(key) {
                if let Some(s) = v.as_str() {
                    return Some(s.to_string());
                }
                if v.is_number() {
                    return Some(v.to_string());
                }
            }
        }
    }
    None
}

// ============================================================================
// Tier 4 & Tier 5: Protocol Semantics, Stateful Lifecycle, Negative Data, BOLA
// ============================================================================

async fn check_etag_conditional_get(
    client: &reqwest::Client,
    op: &DiscoveredOp,
    req: &ConcreteRequest,
    obs: &HttpObservation,
    collector: &mut OracleCollector<'_>,
) {
    let Some(etag) = obs.etag() else {
        return;
    };
    let mut cond_req = req.clone();
    cond_req
        .headers
        .push(("if-none-match".to_string(), etag.to_string()));
    let cond_obs = execute_live_request(client, &collector.cfg.target_url, &cond_req).await;
    if cond_obs.transport_error.is_none() {
        if cond_obs.status == 304 {
            collector.bounded_ok += 1;
        } else if (200..300).contains(&cond_obs.status) {
            collector.push_unique(
                "etag-if-none-match",
                CheckFinding {
                    code: "V074".to_string(),
                    rule: "protocol-etag-not-modified".to_string(),
                    category: CheckCategory::Differential,
                    severity: DiagnosticSeverity::Error,
                    verdict: FindingVerdict::Violated,
                    subject: op.label(),
                    message: format!(
                        "server returned ETag `{etag}` but ignored `If-None-Match: {etag}` (returned {} instead of 304)",
                        cond_obs.status
                    ),
                    location: Some(cond_req.full_url(Some(&collector.cfg.target_url))),
                    fix_hint: Some("Honor `If-None-Match` by returning `304 Not Modified` when the resource ETag matches.".to_string()),
                    counterexample: Some(Counterexample::single(
                        format!("If-None-Match ignored on {}", cond_req.url),
                        cond_req,
                        Some("HTTP 304".to_string()),
                        Some(format!("HTTP {}", cond_obs.status)),
                        true,
                    )),
                },
            );
        }
    }
}

/// Execute a symbolic sequence on the live target (with LIFO cleanup) and check if a
/// custom failure predicate triggers on the observed sequence trace.
async fn execute_live_sequence_for_shrink(
    client: &reqwest::Client,
    base_url: &str,
    auth: Option<&str>,
    steps: &[SymbolicStep],
    delete_template: Option<&str>,
    initial_env: &FxHashMap<String, String>,
) -> Vec<(ConcreteRequest, HttpObservation)> {
    let mut env: FxHashMap<String, String> = initial_env.clone();
    let mut cleanup = LifoCleanupStack::default();
    let mut trace = Vec::with_capacity(steps.len());

    for step in steps {
        let concrete = build_concrete_request(step, &env, auth);
        let obs = execute_live_request(client, base_url, &concrete).await;
        bind_produced_vars(step, &obs, &mut env);

        if step.method.eq_ignore_ascii_case("POST")
            && (200..300).contains(&obs.status)
            && let Some(del_tmpl) = delete_template
            && let Some(id) = obs.extracted_id()
        {
            let mut del_env = env.clone();
            if let Some(first_var) = step.produces.first() {
                del_env.insert(first_var.clone(), id.clone());
            }
            del_env.insert("id".to_string(), id);
            let del_path = substitute_template(del_tmpl, &del_env);
            let del_url = format!("{}{}", base_url.trim_end_matches('/'), del_path);
            cleanup.push(del_url, auth.map(str::to_string));
        }

        trace.push((concrete, obs));
    }

    cleanup.drain(client).await;
    trace
}

async fn run_sandbox_resource_checks(
    client: &reqwest::Client,
    matcher: &MockMatcher,
    group: &CrudResourceGroup,
    check_cfg: &CheckConfig,
    rng: &mut SplitMix64,
    known_parent_ids: &mut FxHashMap<String, String>,
    collector: &mut OracleCollector<'_>,
) {
    let Some(ref create_op) = group.create_op else {
        return;
    };

    let auth_a = collector.cfg.auth_a.as_deref();
    let base_url = collector.cfg.target_url.clone();
    let valid_payload = synthesize_valid_payload(create_op, check_cfg.max_states, rng.next_u64());
    let id_var = group.id_param_name.clone();
    let base_parent_env =
        build_parent_param_env(create_op, known_parent_ids, check_cfg.max_states, false);
    let delete_path_template = group
        .delete_op
        .as_ref()
        .map(|d| d.path_template.clone())
        .or_else(|| {
            Some(format!(
                "{}/{{{id_var}}}",
                group.collection_path.trim_end_matches('/')
            ))
        });
    let item_path_template = group.get_op.as_ref().map_or_else(
        || {
            format!(
                "{}/{{{id_var}}}",
                group.collection_path.trim_end_matches('/')
            )
        },
        |g| g.path_template.clone(),
    );

    // ------------------------------------------------------------------
    // 1. Lockstep Stateful Lifecycle Sequence (ResourceAvailability + UseAfterFree + Tier 1-3)
    // ------------------------------------------------------------------
    let mut seq_steps: Vec<SymbolicStep> = Vec::new();
    let mut next_id = 0usize;

    if let Some(ref list_op) = group.list_op {
        seq_steps.push(SymbolicStep::new(next_id, "GET", &list_op.path_template));
        next_id += 1;
    }

    let mut create_step = SymbolicStep::new(next_id, "POST", &create_op.path_template);
    create_step.body = Some(valid_payload.clone());
    create_step.produces = vec![id_var.clone()];
    seq_steps.push(create_step);
    next_id += 1;

    if group.get_op.is_some() {
        let mut get_step = SymbolicStep::new(next_id, "GET", &item_path_template);
        get_step.consumes = vec![id_var.clone()];
        seq_steps.push(get_step);
        next_id += 1;
    }

    if let Some(ref upd_op) = group.update_op {
        let mut upd_step =
            SymbolicStep::new(next_id, upd_op.method.as_str(), &upd_op.path_template);
        upd_step.body = Some(synthesize_valid_payload(
            upd_op,
            check_cfg.max_states,
            rng.next_u64(),
        ));
        upd_step.consumes = vec![id_var.clone()];
        seq_steps.push(upd_step);
        next_id += 1;
    }

    if let Some(ref del_op) = group.delete_op {
        let mut del_step = SymbolicStep::new(next_id, "DELETE", &del_op.path_template);
        del_step.consumes = vec![id_var.clone()];
        seq_steps.push(del_step);
        next_id += 1;

        if group.get_op.is_some() {
            let mut uaf_get = SymbolicStep::new(next_id, "GET", &item_path_template);
            uaf_get.consumes = vec![id_var.clone()];
            seq_steps.push(uaf_get);
        }
    }

    // Respect `max_depth` while preserving core create/get/delete/uaf checks if within budget.
    if collector.cfg.max_depth > 0 && seq_steps.len() > collector.cfg.max_depth {
        seq_steps.truncate(collector.cfg.max_depth);
    }

    // Execute lockstep against local MockMatcher (theta_M) and live target (theta_S) with LIFO cleanup.
    let mut env_mock: FxHashMap<String, String> = base_parent_env.clone();
    let mut env_live: FxHashMap<String, String> = base_parent_env.clone();
    let mut cleanup = LifoCleanupStack::default();

    let mut created_live_ok = false;
    let mut deleted_live_ok = false;
    let mut resource_availability_violated = false;
    let mut uaf_violated = false;
    let mut item_etag: Option<(String, String)> = None;
    let mut live_trace: Vec<(ConcreteRequest, HttpObservation)> = Vec::new();

    for step in &seq_steps {
        let req_live = build_concrete_request(step, &env_live, auth_a);
        let req_mock = build_concrete_request(step, &env_mock, auth_a);

        let obs_live = execute_live_request(client, &base_url, &req_live).await;
        let obs_mock = execute_mock_request(matcher, &req_mock).await;

        bind_produced_vars(step, &obs_live, &mut env_live);
        if let Some(ref mo) = obs_mock {
            bind_produced_vars(step, mo, &mut env_mock);
        }

        let mut bound_ids = FxHashSet::default();
        for v in env_mock.values().chain(env_live.values()) {
            bound_ids.insert(v.clone());
        }

        // Push created live resource onto LIFO cleanup stack immediately.
        if step.method.eq_ignore_ascii_case("POST") && (200..300).contains(&obs_live.status) {
            created_live_ok = true;
            if let Some(created_id) = env_live.get(&id_var) {
                record_discovered_resource_id(&group.collection_path, created_id, known_parent_ids);
            }
            if let Some(ref del_tmpl) = delete_path_template
                && env_live.contains_key(&id_var)
            {
                let del_path = substitute_template(del_tmpl, &env_live);
                let del_url = format!("{}{}", base_url.trim_end_matches('/'), del_path);
                cleanup.push(del_url, auth_a.map(str::to_string));
            }
        }

        // Evaluate Tier 1-3 for each step (except post-delete UAF check which expects 404).
        let is_post_delete_get = deleted_live_ok && step.method.eq_ignore_ascii_case("GET");
        if !is_post_delete_get {
            let matching_op = match step.method.as_str() {
                "POST" => Some(create_op),
                "GET" if step.consumes.is_empty() => group.list_op.as_ref(),
                "GET" => group.get_op.as_ref(),
                "PUT" | "PATCH" => group.update_op.as_ref(),
                "DELETE" => group.delete_op.as_ref(),
                _ => None,
            };
            if let Some(op_ref) = matching_op {
                collector.evaluate_exchange(
                    op_ref,
                    &req_live,
                    &obs_live,
                    obs_mock.as_ref(),
                    &bound_ids,
                );
            }
        }

        // Track ResourceAvailability: first GET after successful POST must be 200.
        if created_live_ok
            && !deleted_live_ok
            && step.method.eq_ignore_ascii_case("GET")
            && !step.consumes.is_empty()
        {
            if obs_live.status == 200 {
                collector.bounded_ok += 1;
                if let Some(et) = obs_live.etag() {
                    item_etag = Some((req_live.url.clone(), et.to_string()));
                }
            } else if obs_live.transport_error.is_none() {
                resource_availability_violated = true;
            }
        }

        if step.method.eq_ignore_ascii_case("DELETE") && (200..300).contains(&obs_live.status) {
            deleted_live_ok = true;
        }

        // Track UseAfterFree: GET after DELETE must be 404 or 410, NEVER 200!
        if is_post_delete_get && obs_live.transport_error.is_none() {
            if obs_live.status == 404 || obs_live.status == 410 {
                collector.bounded_ok += 1;
            } else if (200..300).contains(&obs_live.status) {
                uaf_violated = true;
            }
        }

        live_trace.push((req_live, obs_live));
        if !created_live_ok && step.method.eq_ignore_ascii_case("POST") {
            break;
        }
    }

    // Drain LIFO cleanup stack unconditionally!
    cleanup.drain(client).await;

    // Report ResourceAvailability (V075) with automatic ddmin shrinking.
    if resource_availability_violated {
        let final_steps = if collector.cfg.shrink && seq_steps.len() > 2 {
            let client_c = client.clone();
            let base_c = base_url.clone();
            let auth_c = auth_a.map(str::to_string);
            let del_c = delete_path_template.clone();
            let env_c = base_parent_env.clone();
            shrink_sequence_async(&seq_steps, move |cand| {
                let cl = client_c.clone();
                let bu = base_c.clone();
                let au = auth_c.clone();
                let dl = del_c.clone();
                let ie = env_c.clone();
                async move {
                    let tr = execute_live_sequence_for_shrink(
                        &cl,
                        &bu,
                        au.as_deref(),
                        &cand,
                        dl.as_deref(),
                        &ie,
                    )
                    .await;
                    let mut saw_create = false;
                    for (r, o) in &tr {
                        if r.method == "POST" && (200..300).contains(&o.status) {
                            saw_create = true;
                        } else if saw_create
                            && r.method == "GET"
                            && o.status != 200
                            && o.transport_error.is_none()
                        {
                            return true;
                        }
                    }
                    false
                }
            })
            .await
        } else {
            seq_steps.clone()
        };

        let cx_steps = if final_steps.len() < seq_steps.len() {
            execute_live_sequence_for_shrink(
                client,
                &base_url,
                auth_a,
                &final_steps,
                delete_path_template.as_deref(),
                &base_parent_env,
            )
            .await
            .into_iter()
            .map(|(r, o)| TraceStep {
                request: r,
                advance_clock_ms: None,
                expected_note: Some("HTTP 200 after creation".to_string()),
                actual_note: Some(format!("HTTP {}", o.status)),
            })
            .collect()
        } else {
            live_trace
                .iter()
                .map(|(r, o)| TraceStep {
                    request: r.clone(),
                    advance_clock_ms: None,
                    expected_note: None,
                    actual_note: Some(format!("HTTP {}", o.status)),
                })
                .collect()
        };

        collector.push_unique(
            "resource-availability",
            CheckFinding {
                code: "V075".to_string(),
                rule: "resource-availability".to_string(),
                category: CheckCategory::Differential,
                severity: DiagnosticSeverity::Error,
                verdict: FindingVerdict::Violated,
                subject: group.collection_path.clone(),
                message: format!(
                    "ResourceAvailability violated on `{}`: newly created resource was not readable with HTTP 200",
                    group.collection_path
                ),
                location: Some(format!("{}{}", base_url.trim_end_matches('/'), group.collection_path)),
                fix_hint: Some("Ensure POST-created resources are immediately readable via GET.".to_string()),
                counterexample: Some(Counterexample {
                    summary: format!("POST -> GET failed on {}", group.collection_path),
                    steps: cx_steps,
                    loop_start: None,
                    self_verified: true,
                    timeline_ascii: None,
                }),
            },
        );
    }

    // Report UseAfterFree (V075) with automatic dependency-preserving ddmin shrinking.
    if uaf_violated {
        let shrunk_steps = if collector.cfg.shrink && seq_steps.len() > 3 {
            let client_c = client.clone();
            let base_c = base_url.clone();
            let auth_c = auth_a.map(str::to_string);
            let del_c = delete_path_template.clone();
            let env_c = base_parent_env.clone();
            shrink_sequence_async(&seq_steps, move |cand| {
                let cl = client_c.clone();
                let bu = base_c.clone();
                let au = auth_c.clone();
                let dl = del_c.clone();
                let ie = env_c.clone();
                async move {
                    let tr = execute_live_sequence_for_shrink(
                        &cl,
                        &bu,
                        au.as_deref(),
                        &cand,
                        dl.as_deref(),
                        &ie,
                    )
                    .await;
                    let mut created = false;
                    let mut deleted = false;
                    for (r, o) in &tr {
                        if r.method == "POST" && (200..300).contains(&o.status) {
                            created = true;
                        } else if created && r.method == "DELETE" && (200..300).contains(&o.status)
                        {
                            deleted = true;
                        } else if deleted && r.method == "GET" && (200..300).contains(&o.status) {
                            return true;
                        }
                    }
                    false
                }
            })
            .await
        } else {
            seq_steps.clone()
        };

        let shrunk_trace = execute_live_sequence_for_shrink(
            client,
            &base_url,
            auth_a,
            &shrunk_steps,
            delete_path_template.as_deref(),
            &base_parent_env,
        )
        .await;
        let cx_steps: Vec<TraceStep> = shrunk_trace
            .into_iter()
            .map(|(r, o)| {
                let expected = if r.method == "GET" {
                    Some("HTTP 404 or 410 after DELETE".to_string())
                } else {
                    Some("HTTP 2xx".to_string())
                };
                TraceStep {
                    request: r,
                    advance_clock_ms: None,
                    expected_note: expected,
                    actual_note: Some(format!("HTTP {}", o.status)),
                }
            })
            .collect();

        collector.push_unique(
            "use-after-free",
            CheckFinding {
                code: "V075".to_string(),
                rule: "use-after-free".to_string(),
                category: CheckCategory::Differential,
                severity: DiagnosticSeverity::Error,
                verdict: FindingVerdict::Violated,
                subject: group.collection_path.clone(),
                message: format!(
                    "UseAfterFree violated on `{}`: GET after DELETE returned 2xx instead of 404/410 (shrunk to {} steps)",
                    group.collection_path,
                    cx_steps.len()
                ),
                location: Some(format!("{}{}", base_url.trim_end_matches('/'), group.collection_path)),
                fix_hint: Some("Ensure DELETE removes or tombstones the resource so subsequent GETs return 404 or 410.".to_string()),
                counterexample: Some(Counterexample {
                    summary: format!(
                        "POST -> DELETE -> GET returned 200 on {}",
                        group.collection_path
                    ),
                    steps: cx_steps,
                    loop_start: None,
                    self_verified: true,
                    timeline_ascii: None,
                }),
            },
        );
    }

    // ------------------------------------------------------------------
    // 2. Tier 4: Stale If-Match (412) & Idempotency-Key Replay / Mismatch (V074)
    // ------------------------------------------------------------------
    if let (Some((item_url_rel, _etag)), Some(upd_op)) = (item_etag, &group.update_op) {
        // Re-create a temporary resource, send stale If-Match, and clean up.
        let mut temp_cleanup = LifoCleanupStack::default();
        let post_step = SymbolicStep {
            body: Some(valid_payload.clone()),
            produces: vec![id_var.clone()],
            ..SymbolicStep::new(0, "POST", &create_op.path_template)
        };
        let mut env = base_parent_env.clone();
        let req_post = build_concrete_request(&post_step, &env, auth_a);
        let obs_post = execute_live_request(client, &base_url, &req_post).await;
        bind_produced_vars(&post_step, &obs_post, &mut env);
        if (200..300).contains(&obs_post.status)
            && let Some(ref del_tmpl) = delete_path_template
            && env.contains_key(&id_var)
        {
            let del_path = substitute_template(del_tmpl, &env);
            temp_cleanup.push(
                format!("{}{}", base_url.trim_end_matches('/'), del_path),
                auth_a.map(str::to_string),
            );
            let upd_path = substitute_template(&upd_op.path_template, &env);
            let mut stale_req = ConcreteRequest::new(upd_op.method.as_str(), upd_path);
            stale_req.headers.push((
                "if-match".to_string(),
                "\"stale-ferrimock-etag-000\"".to_string(),
            ));
            stale_req
                .headers
                .push(("content-type".to_string(), "application/json".to_string()));
            if let Some(a) = auth_a {
                stale_req
                    .headers
                    .push(("authorization".to_string(), a.to_string()));
            }
            stale_req.body = Some(
                serde_json::to_string(&synthesize_valid_payload(
                    upd_op,
                    check_cfg.max_states,
                    rng.next_u64(),
                ))
                .unwrap_or_default(),
            );
            let stale_obs = execute_live_request(client, &base_url, &stale_req).await;
            if stale_obs.status == 412 {
                collector.bounded_ok += 1;
            } else if (200..300).contains(&stale_obs.status) {
                collector.push_unique(
                    "stale-if-match",
                    CheckFinding {
                        code: "V074".to_string(),
                        rule: "protocol-stale-if-match".to_string(),
                        category: CheckCategory::Differential,
                        severity: DiagnosticSeverity::Error,
                        verdict: FindingVerdict::Violated,
                        subject: upd_op.label(),
                        message: format!(
                            "endpoint `{item_url_rel}` exposes ETag but accepted stale `If-Match` with HTTP {} instead of 412",
                            stale_obs.status
                        ),
                        location: Some(stale_req.full_url(Some(&base_url))),
                        fix_hint: Some("Validate `If-Match` against the current ETag and reject mismatches with 412 Precondition Failed.".to_string()),
                        counterexample: Some(Counterexample::single(
                            format!("stale If-Match accepted on {}", stale_req.url),
                            stale_req,
                            Some("HTTP 412".to_string()),
                            Some(format!("HTTP {}", stale_obs.status)),
                            true,
                        )),
                    },
                );
            }
        }
        temp_cleanup.drain(client).await;
    }

    // Idempotency-Key check: replay with same payload, then conflict with mutated payload.
    {
        let mut idem_cleanup = LifoCleanupStack::default();
        let idem_key = format!("ferrimock-diff-idem-{}", rng.next_u64());
        let mut step1 = SymbolicStep::new(0, "POST", &create_op.path_template);
        step1
            .headers
            .push(("idempotency-key".to_string(), idem_key.clone()));
        step1.body = Some(valid_payload.clone());
        let req1 = build_concrete_request(&step1, &base_parent_env, auth_a);
        let obs1 = execute_live_request(client, &base_url, &req1).await;

        if (200..300).contains(&obs1.status)
            && let Some(id1) = obs1.extracted_id()
        {
            if let Some(ref del_tmpl) = delete_path_template {
                let mut e = base_parent_env.clone();
                e.insert(id_var.clone(), id1.clone());
                let dp = substitute_template(del_tmpl, &e);
                idem_cleanup.push(
                    format!("{}{}", base_url.trim_end_matches('/'), dp),
                    auth_a.map(str::to_string),
                );
            }

            let obs2 = execute_live_request(client, &base_url, &req1).await;
            if (200..300).contains(&obs2.status)
                && let Some(id2) = obs2.extracted_id()
            {
                if id2 == id1 {
                    // Server honors Idempotency-Key on replay! Now check payload mismatch rejection.
                    let mut mutated = valid_payload.clone();
                    if let Some(obj) = mutated.as_object_mut() {
                        obj.insert("_ferrimock_mutated".to_string(), json!(true));
                    }
                    let mut step3 = SymbolicStep::new(1, "POST", &create_op.path_template);
                    step3
                        .headers
                        .push(("idempotency-key".to_string(), idem_key));
                    step3.body = Some(mutated);
                    let req3 = build_concrete_request(&step3, &base_parent_env, auth_a);
                    let obs3 = execute_live_request(client, &base_url, &req3).await;
                    if obs3.status == 409 || obs3.status == 422 {
                        collector.bounded_ok += 1;
                    } else if (200..300).contains(&obs3.status) {
                        collector.push_unique(
                            "idempotency-payload-mismatch",
                            CheckFinding {
                                code: "V074".to_string(),
                                rule: "protocol-idempotency-mismatch".to_string(),
                                category: CheckCategory::Differential,
                                severity: DiagnosticSeverity::Error,
                                verdict: FindingVerdict::Violated,
                                subject: create_op.label(),
                                message: format!(
                                    "server reused `Idempotency-Key` with a DIFFERENT payload and returned HTTP {} instead of 409/422",
                                    obs3.status
                                ),
                                location: Some(req3.full_url(Some(&base_url))),
                                fix_hint: Some("Hash request payload per Idempotency-Key and return 409/422 on payload mismatch.".to_string()),
                                counterexample: Some(Counterexample::single(
                                    format!("Idempotency-Key payload mismatch accepted on {}", req3.url),
                                    req3,
                                    Some("HTTP 409 or 422".to_string()),
                                    Some(format!("HTTP {}", obs3.status)),
                                    true,
                                )),
                            },
                        );
                    }
                } else if let Some(ref del_tmpl) = delete_path_template {
                    // Clean up the second created resource too.
                    let mut e = base_parent_env.clone();
                    e.insert(id_var.clone(), id2);
                    let dp = substitute_template(del_tmpl, &e);
                    idem_cleanup.push(
                        format!("{}{}", base_url.trim_end_matches('/'), dp),
                        auth_a.map(str::to_string),
                    );
                }
            }
        }
        idem_cleanup.drain(client).await;
    }

    // ------------------------------------------------------------------
    // 3. Tier 5: NegativeDataRejection (ST201 / V076) with Payload Shrinking
    // ------------------------------------------------------------------
    let negatives = synthesize_negative_payloads(create_op, &valid_payload);
    for (reason, neg_payload) in negatives {
        let mut neg_cleanup = LifoCleanupStack::default();
        let mut neg_step = SymbolicStep::new(0, "POST", &create_op.path_template);
        neg_step.body = Some(neg_payload);

        let neg_req = build_concrete_request(&neg_step, &base_parent_env, auth_a);
        let neg_obs = execute_live_request(client, &base_url, &neg_req).await;

        if (200..300).contains(&neg_obs.status) {
            if let Some(id) = neg_obs.extracted_id()
                && let Some(ref del_tmpl) = delete_path_template
            {
                let mut e = base_parent_env.clone();
                e.insert(id_var.clone(), id);
                let dp = substitute_template(del_tmpl, &e);
                neg_cleanup.push(
                    format!("{}{}", base_url.trim_end_matches('/'), dp),
                    auth_a.map(str::to_string),
                );
            }
            neg_cleanup.drain(client).await;

            // Shrink the failing negative payload if enabled!
            let final_step = if collector.cfg.shrink {
                let client_c = client.clone();
                let base_c = base_url.clone();
                let auth_c = auth_a.map(str::to_string);
                let del_c = delete_path_template.clone();
                let id_var_c = id_var.clone();
                let validator_c = create_op.validator.clone();
                let op_c = create_op.operation.clone();
                let env_c = base_parent_env.clone();

                shrink_step_async(&neg_step, move |cand| {
                    let cl = client_c.clone();
                    let bu = base_c.clone();
                    let au = auth_c.clone();
                    let dl = del_c.clone();
                    let iv = id_var_c.clone();
                    let vc = validator_c.clone();
                    let oc = op_c.clone();
                    let pe = env_c.clone();
                    async move {
                        // Candidate must STILL be contract-invalid for this operation!
                        let Some(ref body_val) = cand.body else {
                            return false;
                        };
                        if let (Some(v), Some(op)) = (&vc, &oc) {
                            let schema_ref = op
                                .request_content_types
                                .iter()
                                .find_map(|m| m.schema.as_ref())
                                .or(op.request_body.as_ref());
                            if let Some(sref) = schema_ref {
                                let errs = v.validate_value(
                                    sref,
                                    body_val,
                                    ferrimock::spec::validate::ValidationDirection::Request,
                                );
                                if errs.is_empty() {
                                    return false;
                                }
                            }
                        }
                        let req = build_concrete_request(&cand, &pe, au.as_deref());
                        let obs = execute_live_request(&cl, &bu, &req).await;
                        if (200..300).contains(&obs.status) {
                            if let Some(id) = obs.extracted_id()
                                && let Some(ref del_tmpl) = dl
                            {
                                let mut e = pe;
                                e.insert(iv, id);
                                let dp = substitute_template(del_tmpl, &e);
                                let mut c = LifoCleanupStack::default();
                                c.push(format!("{}{}", bu.trim_end_matches('/'), dp), au);
                                c.drain(&cl).await;
                            }
                            return true;
                        }
                        false
                    }
                })
                .await
            } else {
                neg_step
            };

            let final_req = build_concrete_request(&final_step, &base_parent_env, auth_a);
            collector.push_unique(
                &format!("negative:{reason}"),
                CheckFinding {
                    code: "V076".to_string(),
                    rule: "negative-data-rejection".to_string(),
                    category: CheckCategory::Differential,
                    severity: DiagnosticSeverity::Error,
                    verdict: FindingVerdict::Violated,
                    subject: create_op.label(),
                    message: format!(
                        "NegativeDataRejection (ST201) violated: invalid payload ({reason}) was accepted with HTTP {} instead of 4xx",
                        neg_obs.status
                    ),
                    location: Some(final_req.full_url(Some(&base_url))),
                    fix_hint: Some("Validate request payloads against the OpenAPI schema and return 400/422 on invalid input.".to_string()),
                    counterexample: Some(Counterexample::single(
                        format!("invalid payload ({reason}) accepted with HTTP {}", neg_obs.status),
                        final_req,
                        Some("HTTP 400 or 422".to_string()),
                        Some(format!("HTTP {}", neg_obs.status)),
                        true,
                    )),
                },
            );
        } else if (400..500).contains(&neg_obs.status) {
            collector.bounded_ok += 1;
        } else if neg_obs.status >= 500 {
            collector.push_unique(
                &format!("negative-5xx:{reason}"),
                CheckFinding {
                    code: "V076".to_string(),
                    rule: "negative-data-rejection".to_string(),
                    category: CheckCategory::Differential,
                    severity: DiagnosticSeverity::Error,
                    verdict: FindingVerdict::Violated,
                    subject: create_op.label(),
                    message: format!(
                        "NegativeDataRejection (ST201) violated: invalid payload ({reason}) crashed server with HTTP {}",
                        neg_obs.status
                    ),
                    location: Some(neg_req.full_url(Some(&base_url))),
                    fix_hint: Some("Handle malformed/invalid input cleanly with HTTP 400/422 instead of 5xx.".to_string()),
                    counterexample: Some(Counterexample::single(
                        format!("invalid payload ({reason}) caused HTTP {}", neg_obs.status),
                        neg_req,
                        Some("HTTP 400 or 422".to_string()),
                        Some(format!("HTTP {}", neg_obs.status)),
                        true,
                    )),
                },
            );
        }
    }

    // ------------------------------------------------------------------
    // 4. Tier 5: CrossTenantBola / IgnoredAuth (V077)
    // ------------------------------------------------------------------
    if let (Some(tok_a), Some(tok_b)) = (
        collector.cfg.auth_a.as_deref(),
        collector.cfg.auth_b.as_deref(),
    ) {
        let mut bola_cleanup = LifoCleanupStack::default();
        let mut create_a = SymbolicStep::new(0, "POST", &create_op.path_template);
        create_a.body = Some(valid_payload);
        create_a.produces = vec![id_var.clone()];

        let mut env = base_parent_env;
        let req_a = build_concrete_request(&create_a, &env, Some(tok_a));
        let obs_a = execute_live_request(client, &base_url, &req_a).await;
        bind_produced_vars(&create_a, &obs_a, &mut env);

        if (200..300).contains(&obs_a.status) && env.contains_key(&id_var) {
            if let Some(ref del_tmpl) = delete_path_template {
                let dp = substitute_template(del_tmpl, &env);
                bola_cleanup.push(
                    format!("{}{}", base_url.trim_end_matches('/'), dp),
                    Some(tok_a.to_string()),
                );
            }

            let item_path = substitute_template(&item_path_template, &env);
            // Attempt GET as tenant B and unauthenticated.
            for (label, auth_opt) in [("tenant B", Some(tok_b)), ("unauthenticated", None)] {
                let mut probe = ConcreteRequest::new("GET", item_path.clone());
                if let Some(a) = auth_opt {
                    probe
                        .headers
                        .push(("authorization".to_string(), a.to_string()));
                }
                let probe_obs = execute_live_request(client, &base_url, &probe).await;
                if matches!(probe_obs.status, 401 | 403 | 404) {
                    collector.bounded_ok += 1;
                } else if (200..300).contains(&probe_obs.status) {
                    let rule = if auth_opt.is_some() {
                        "cross-tenant-bola"
                    } else {
                        "ignored-auth"
                    };
                    collector.push_unique(
                        &format!("{rule}:{label}"),
                        CheckFinding {
                            code: "V077".to_string(),
                            rule: rule.to_string(),
                            category: CheckCategory::Differential,
                            severity: DiagnosticSeverity::Error,
                            verdict: FindingVerdict::Violated,
                            subject: item_path.clone(),
                            message: format!(
                                "resource created by tenant A was readable by {label} with HTTP {} (expected 401/403/404)",
                                probe_obs.status
                            ),
                            location: Some(probe.full_url(Some(&base_url))),
                            fix_hint: Some("Enforce object-level authorization checks on every resource endpoint.".to_string()),
                            counterexample: Some(Counterexample {
                                summary: format!("BOLA / ignored-auth on {item_path} ({label})"),
                                steps: vec![
                                    TraceStep {
                                        request: req_a.clone(),
                                        advance_clock_ms: None,
                                        expected_note: Some("HTTP 201 as tenant A".to_string()),
                                        actual_note: Some(format!("HTTP {}", obs_a.status)),
                                    },
                                    TraceStep {
                                        request: probe,
                                        advance_clock_ms: None,
                                        expected_note: Some("HTTP 401, 403, or 404".to_string()),
                                        actual_note: Some(format!("HTTP {}", probe_obs.status)),
                                    },
                                ],
                                loop_start: None,
                                self_verified: true,
                                timeline_ascii: None,
                            }),
                        },
                    );
                }
            }
        }
        bola_cleanup.drain(client).await;
    }
}

// ============================================================================
// Public Entry Point
// ============================================================================

/// Execute bidirectional differential refinement, contract validation, Segura
/// metamorphic relations, and (in [`DiffMode::Sandbox`]) stateful CRUD/security
/// checks against a live target URL.
pub async fn check_against_live(
    registry: &MockRegistry,
    openapi_tables: &[Arc<OperationTable>],
    cfg: &DifferentialConfig,
    check_cfg: &CheckConfig,
) -> CheckReport {
    let start = Instant::now();
    let timeout = Duration::from_millis(cfg.timeout_ms.max(100));
    let client = reqwest::Client::builder()
        .timeout(timeout)
        .build()
        .unwrap_or_default();
    let matcher = MockMatcher::new(registry.clone());

    // Merge OpenAPI tables from both explicit parameter and `registry.world()`.
    let mut all_tables: Vec<Arc<OperationTable>> = openapi_tables.to_vec();
    for loaded in registry.world().schemas() {
        if let Binding::OpenApi(table) = loaded.binding
            && !all_tables.iter().any(|t| Arc::ptr_eq(t, &table))
        {
            all_tables.push(table);
        }
    }

    // Respect `check_cfg.rules`: run all differential checks when rules are empty,
    // default static set, or explicitly include `Differential`; otherwise run only
    // the requested categories.
    let run_default_diff = check_cfg.rules.is_empty()
        || check_cfg.includes(CheckCategory::Differential)
        || check_cfg.rules == CheckCategory::DEFAULT_STATIC;
    let run_contract = run_default_diff || check_cfg.includes(CheckCategory::Contract);
    let run_differential = run_default_diff;
    let run_linearizability =
        run_default_diff || check_cfg.includes(CheckCategory::Linearizability);

    let discovered = discover_operations(registry, &all_tables);
    let mut collector = OracleCollector::new(cfg, run_contract, run_differential);
    let empty_ids: FxHashSet<String> = FxHashSet::default();
    let auth_a = cfg.auth_a.as_deref();
    let mut known_parent_ids: FxHashMap<String, String> = FxHashMap::default();

    // 1. Read-only GET checks (Tier 1 Availability, Tier 2 OpenAPI Contract,
    //    Tier 3 Bidirectional Refinement, Tier 4 ETag/If-None-Match, Tier 6 Segura MRs).
    //    Runs in BOTH `DiffMode::Safe` and `DiffMode::Sandbox`.
    //    Execute parameterless GETs first so real parent IDs can be harvested for nested GETs.
    if run_contract || run_differential {
        let mut get_ops: Vec<&DiscoveredOp> = discovered
            .iter()
            .filter(|op| op.method == Method::GET)
            .collect();
        get_ops.sort_by_key(|op| (op.param_names.len(), op.path_template.clone()));

        for op in get_ops {
            // Skip item-level GETs (`/{id}`) in Safe read-only sweep unless we harvested a
            // real parent ID or it's a nested collection (`/orgs/{orgId}/projects`)!
            let is_item_get = op.parent_collection().is_some();
            if is_item_get {
                let trailing_ok = op.trailing_param().is_some_and(|p| {
                    known_parent_ids.contains_key(&p)
                        || known_parent_ids.contains_key(&p.to_ascii_lowercase())
                });
                if !trailing_ok {
                    continue;
                }
            }

            let param_env = if op.has_path_params() {
                build_parent_param_env(op, &known_parent_ids, check_cfg.max_states, false)
            } else {
                FxHashMap::default()
            };
            let step = SymbolicStep::new(0, "GET", &op.path_template);
            let req = build_concrete_request(&step, &param_env, auth_a);

            let live_obs = execute_live_request(&client, &cfg.target_url, &req).await;
            let mock_obs = execute_mock_request(&matcher, &req).await;

            // Harvest real IDs from collection GET responses for nested child endpoints.
            if !is_item_get
                && live_obs.transport_error.is_none()
                && (200..300).contains(&live_obs.status)
                && let Some(ref lj) = live_obs.json
                && let Some(first_id) = extract_list_items(lj)
                    .and_then(|items| items.first())
                    .and_then(extract_id_from_json)
            {
                record_discovered_resource_id(&op.path_template, &first_id, &mut known_parent_ids);
            }

            collector.evaluate_exchange(op, &req, &live_obs, mock_obs.as_ref(), &empty_ids);

            if run_differential
                && live_obs.transport_error.is_none()
                && (200..300).contains(&live_obs.status)
            {
                check_etag_conditional_get(&client, op, &req, &live_obs, &mut collector).await;
                run_metamorphic_relations(&client, op, &req, &live_obs, &mut collector).await;
            }
        }
    }

    // 2. Stateful Sandbox checks (CRUD lifecycle, UseAfterFree, ResourceAvailability,
    //    NegativeDataRejection, Idempotency-Key, stale If-Match, CrossTenantBola).
    if cfg.mode == DiffMode::Sandbox && run_differential {
        let groups = group_crud_resources(&discovered);
        let mut rng = SplitMix64::new(cfg.seed);
        let budget = cfg.max_sequences.max(1);
        for group in groups.iter().take(budget) {
            run_sandbox_resource_checks(
                &client,
                &matcher,
                group,
                check_cfg,
                &mut rng,
                &mut known_parent_ids,
                &mut collector,
            )
            .await;
        }
    }

    // 3. Optional active concurrency linearizability checks.
    //    CRITICAL SAFETY GUARD: NEVER run mutating concurrency probes in `DiffMode::Safe`!
    if let Some(conc) = cfg.concurrency
        && conc > 1
        && run_linearizability
    {
        if cfg.mode == DiffMode::Sandbox {
            let lin_cfg = LinearizabilityConfig {
                timeout_ms: cfg.timeout_ms.max(2_000),
                ..LinearizabilityConfig::default()
            };
            let lin_report = run_concurrent_protocol_checks_with_context(
                &cfg.target_url,
                conc,
                &all_tables,
                cfg.auth_a.as_deref(),
                &lin_cfg,
            )
            .await;
            collector.bounded_ok += lin_report.bounded_ok_count;
            for f in lin_report.findings {
                let detail = f.message.clone();
                collector.push_unique(&detail, f);
            }
        } else {
            collector.push_unique(
                "concurrency-requires-sandbox",
                CheckFinding {
                    code: "U080".to_string(),
                    rule: "concurrency-requires-sandbox".to_string(),
                    category: CheckCategory::Linearizability,
                    severity: DiagnosticSeverity::Info,
                    verdict: FindingVerdict::Unchecked,
                    subject: cfg.target_url.clone(),
                    message: format!(
                        "Skipped concurrent write linearizability checks (concurrency={conc}) in Safe mode; re-run with `--mode sandbox` to enable mutating concurrency probes."
                    ),
                    location: Some(cfg.target_url.clone()),
                    fix_hint: Some("Pass `--mode sandbox` alongside `--concurrency` to execute concurrent write checks against a sandbox target.".to_string()),
                    counterexample: None,
                },
            );
        }
    }

    let elapsed_ms = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
    let mut effective_cfg = check_cfg.clone();
    if run_differential && !effective_cfg.includes(CheckCategory::Differential) {
        effective_cfg.rules.push(CheckCategory::Differential);
    }
    if run_linearizability
        && cfg.concurrency.is_some_and(|n| n > 1)
        && !effective_cfg.includes(CheckCategory::Linearizability)
    {
        effective_cfg.rules.push(CheckCategory::Linearizability);
    }

    CheckReport::from_parts(
        collector.findings,
        0,
        collector.bounded_ok,
        elapsed_ms,
        &effective_cfg,
    )
}

/// Helper to construct a clean JSON object with a single field removed (useful for tests).
#[must_use]
pub fn without_json_key(val: &JsonValue, key: &str) -> JsonValue {
    match val {
        JsonValue::Object(map) => {
            let mut next = JsonMap::with_capacity(map.len());
            for (k, v) in map {
                if k != key {
                    next.insert(k.clone(), v.clone());
                }
            }
            JsonValue::Object(next)
        }
        other => other.clone(),
    }
}
