//! Lockstep bidirectional differential refinement & metamorphic oracles.
//!
//! Implements Tretmans `ioco`-inspired bidirectional differential refinement between
//! a local in-process [`MockRegistry`] and a live HTTP server (`target_url`):
//! - **Lockstep Dual Execution ($\theta_M \ne \theta_S$):** Drives abstract symbolic
//!   sequences simultaneously against local `MockMatcher` and live `reqwest::Client`,
//!   binding concrete resource IDs into separate environments $\theta_M$ and $\theta_S$.
//! - **Ownership:** In [`DiffMode::Sandbox`], a resource is only updated or deleted
//!   when this run is known to have created it. Everything created is deleted again,
//!   newest first, and whatever could not be is reported.
//! - **6-Tier Conformance Oracle:**
//!   1. `V070` Availability (no `5xx`, valid UTF-8/JSON, within timeout)
//!   2. `V071` OpenAPI Contract (`ContractValidator::validate_response`)
//!   3. `V072` Provider Breaking Drift (Error) vs `V073` Stale Mock Drift (Warning)
//!   4. `V074` Protocol Semantics (`ETag`/`If-None-Match` `304`, stale `If-Match` `412`, `Idempotency-Key`)
//!   5. `V075`–`V077` Lifecycle & Security (`ResourceAvailability`, `UseAfterFree`, `NegativeDataRejection`/`ST201`, `CrossTenantBola`/`IgnoredAuth`)
//!   6. `V078` Zero-LLM Segura Metamorphic Relations (`MR-Limit`, `MR-Filter-Soundness`, `MR-Pagination-Partition`, `MR-Read-Idempotence`)
//! - **Automatic Shrinking:** Minimizes failing sequences and payloads via [`crate::shrink`]
//!   and re-executes the result: `self_verified` means the violation happened again.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use ferrimock::core::world::Binding;
use ferrimock::engine::har_diff::is_breaking_status_change;
use ferrimock::engine::{MockAction, MockMatcher, MockRegistry, SplitMix64};
use ferrimock::spec::infer::openapi::document::{
    Operation, OperationTable, ParamIn, Parameter, Property, SchemaBook, SchemaKind, SchemaNode,
    SchemaRef, ValidationRules,
};
use ferrimock::spec::validate::{ContractValidator, ValidationDirection};
use ferrimock::type_detector::{FieldType, TypeDetector, semantic};
use ferrimock::types::{MockDefinition, UrlPattern};
use http::header::{HeaderName, HeaderValue};
use http::{HeaderMap, Method, StatusCode};
use rustc_hash::{FxHashMap, FxHashSet};
use serde::{Deserialize, Serialize};
use serde_json::{Map as JsonMap, Value as JsonValue, json};

use crate::linearizability::{LinearizabilityConfig, run_concurrent_protocol_checks_with_context};
use crate::report::{CheckOutcome, CheckReport};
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
    /// Maximum stateful sequences to run in `Sandbox` mode. Each collection gets
    /// one before any gets a second with other values; collections that get none
    /// are named in a `U070` finding.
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
            max_depth: 8,
            shrink: true,
            seed: 0x5EED_CAFE_u64,
            concurrency: None,
            timeout_ms: 5_000,
        }
    }
}

// ============================================================================
// Live Session: the only path to the target
// ============================================================================

/// How one response bears on whether the request took effect.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Reply {
    /// 2xx other than 202.
    Applied,
    /// 202: will take effect later, or not at all.
    Accepted,
    NotModified,
    Missing,
    PreconditionFailed,
    /// The body or parameters were not acceptable.
    Rejected,
    Denied,
    /// Turned away without being applied: conflict, lock, rate limit, overload.
    Refused,
    /// No response, or a failure part-way through: the effect is unknown.
    Unknown,
    /// The request never left this process.
    NotSent,
    Other,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct HttpObservation {
    pub(crate) status: u16,
    headers: BTreeMap<String, String>,
    body: Vec<u8>,
    pub(crate) json: Option<JsonValue>,
    content_type: Option<String>,
    transport_error: Option<String>,
    not_sent: bool,
}

impl HttpObservation {
    fn failed(error: String, not_sent: bool) -> Self {
        Self {
            transport_error: Some(error),
            not_sent,
            ..Self::default()
        }
    }

    pub(crate) fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).map(String::as_str)
    }

    pub(crate) fn etag(&self) -> Option<&str> {
        self.headers.get("etag").map(String::as_str)
    }

    pub(crate) fn reply(&self) -> Reply {
        if self.not_sent {
            return Reply::NotSent;
        }
        if self.transport_error.is_some() {
            return Reply::Unknown;
        }
        match self.status {
            202 => Reply::Accepted,
            200..=299 => Reply::Applied,
            304 => Reply::NotModified,
            404 | 410 => Reply::Missing,
            412 => Reply::PreconditionFailed,
            400 | 413 | 415 | 422 => Reply::Rejected,
            401 | 403 => Reply::Denied,
            408 | 409 | 423 | 425 | 428 | 429 | 503 => Reply::Refused,
            500..=599 => Reply::Unknown,
            _ => Reply::Other,
        }
    }

    /// One-line account of the response for diagnostics.
    pub(crate) fn summary(&self) -> String {
        self.transport_error
            .clone()
            .unwrap_or_else(|| format!("HTTP {}", self.status))
    }

    /// The object holding the resource's own fields, unwrapping an envelope.
    pub(crate) fn record(&self) -> Option<&JsonMap<String, JsonValue>> {
        unwrap_envelope(self.json.as_ref()?)
    }

    fn declares_json(&self) -> bool {
        self.content_type
            .as_deref()
            .is_some_and(|ct| ct.to_ascii_lowercase().contains("json"))
    }

    fn retry_delay(&self, attempt: u32) -> Option<Duration> {
        const LONGEST_WAIT: Duration = Duration::from_secs(2);
        let wait = self
            .headers
            .get("retry-after")
            .and_then(|v| v.trim().parse::<u64>().ok())
            .map_or(Duration::from_millis(50 << attempt), Duration::from_secs);
        (wait <= LONGEST_WAIT).then_some(wait)
    }
}

fn unwrap_envelope(value: &JsonValue) -> Option<&JsonMap<String, JsonValue>> {
    let obj = value.as_object()?;
    if obj.contains_key("id") {
        return Some(obj);
    }
    for key in ["data", "item", "result", "resource"] {
        if let Some(inner) = obj.get(key).and_then(JsonValue::as_object) {
            return Some(inner);
        }
    }
    match (obj.len(), obj.values().next()) {
        (1, Some(JsonValue::Object(inner))) => Some(inner),
        _ => Some(obj),
    }
}

/// A resource this run brought into being.
struct Created {
    path: String,
    auth: Option<String>,
    deletable: bool,
    live: bool,
}

/// Everything known about what this run created, and what it must not touch.
#[derive(Default)]
struct Ledger {
    created: Vec<Created>,
    /// Item paths that were already listed before the run created anything.
    foreign: FxHashSet<String>,
    /// Collections whose existing items were recorded in `foreign`.
    listed: FxHashSet<String>,
    undeletable: Vec<String>,
    leaked: Vec<String>,
}

impl Ledger {
    fn owns(&self, path: &str) -> bool {
        self.created.iter().any(|c| {
            path.strip_prefix(c.path.as_str())
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
        })
    }
}

/// What came of asking the server to create something.
pub(crate) struct Creation {
    pub(crate) request: ConcreteRequest,
    pub(crate) observation: HttpObservation,
    /// Identifier and item path, once the resource is known to be ours.
    pub(crate) owned: Option<(String, String)>,
    /// Values in the request that no other record can hold.
    unique: Vec<(String, JsonValue)>,
}

impl Creation {
    pub(crate) fn problem(&self) -> String {
        let why = match self.observation.reply() {
            Reply::Applied => {
                "succeeded, but no identifier of a newly created resource could be read from it"
            }
            Reply::Accepted => "was only accepted for later processing",
            Reply::Rejected => "did not accept the body generated from the specification",
            Reply::Denied => "was not authorized",
            _ => "failed",
        };
        format!(
            "{} {} {why} ({})",
            self.request.method,
            self.request.url,
            self.observation.summary()
        )
    }
}

/// Client for one target that enforces what the run may touch.
///
/// Safe mode sends nothing but `GET`. In sandbox mode a method that changes an
/// existing resource is only sent to a path this run created. Both rules live
/// here rather than in the checks, so a check cannot get them wrong.
#[derive(Clone)]
pub(crate) struct LiveSession {
    read: reqwest::Client,
    write: reqwest::Client,
    pub(crate) base_url: String,
    pub(crate) auth: Option<String>,
    mode: DiffMode,
    run_id: u32,
    counter: Arc<AtomicU64>,
    ledger: Arc<Mutex<Ledger>>,
}

/// Follow redirects within the target only: a redirect must not carry a probe
/// to a host nobody asked to have probed.
pub(crate) fn same_origin_redirects(follow: fn(StatusCode) -> bool) -> reqwest::redirect::Policy {
    reqwest::redirect::Policy::custom(move |attempt| {
        let same_origin = attempt
            .previous()
            .last()
            .is_some_and(|from| from.origin() == attempt.url().origin());
        if same_origin && attempt.previous().len() <= 5 && follow(attempt.status()) {
            attempt.follow()
        } else {
            attempt.stop()
        }
    })
}

/// Send one request and read all of its response.
pub(crate) async fn exchange(
    client: &reqwest::Client,
    base_url: &str,
    req: &ConcreteRequest,
) -> HttpObservation {
    let Ok(method) = reqwest::Method::from_bytes(req.method.as_bytes()) else {
        return HttpObservation::failed(format!("invalid HTTP method `{}`", req.method), true);
    };
    let mut builder = client.request(method, req.full_url(Some(base_url)));
    for (k, v) in &req.headers {
        builder = builder.header(k.as_str(), v.as_str());
    }
    if let Some(ref body) = req.body {
        builder = builder.body(body.clone());
    }

    let resp = match builder.send().await {
        Ok(resp) => resp,
        Err(err) => {
            let not_sent = err.is_connect() || err.is_builder();
            return HttpObservation::failed(err.to_string(), not_sent);
        }
    };
    let status = resp.status().as_u16();
    let headers: BTreeMap<String, String> = resp
        .headers()
        .iter()
        .filter_map(|(k, v)| Some((k.as_str().to_string(), v.to_str().ok()?.to_string())))
        .collect();
    let body = match resp.bytes().await {
        Ok(body) => body.to_vec(),
        Err(err) => return HttpObservation::failed(err.to_string(), false),
    };
    HttpObservation {
        status,
        content_type: headers.get("content-type").cloned(),
        headers,
        json: serde_json::from_slice(&body).ok(),
        body,
        transport_error: None,
        not_sent: false,
    }
}

/// [`exchange`], waiting out a rate limit the server announces.
pub(crate) async fn exchange_paced(
    client: &reqwest::Client,
    base_url: &str,
    req: &ConcreteRequest,
) -> HttpObservation {
    for attempt in 0..3u32 {
        let obs = exchange(client, base_url, req).await;
        let Some(delay) = obs.retry_delay(attempt).filter(|_| obs.status == 429) else {
            return obs;
        };
        tokio::time::sleep(delay).await;
    }
    exchange(client, base_url, req).await
}

impl LiveSession {
    pub(crate) fn new(
        base_url: &str,
        timeout_ms: u64,
        mode: DiffMode,
        auth: Option<&str>,
        seed: u64,
    ) -> Option<Self> {
        let client = |follow: fn(StatusCode) -> bool| {
            reqwest::Client::builder()
                .timeout(Duration::from_millis(timeout_ms.max(100)))
                .redirect(same_origin_redirects(follow))
                .build()
                .ok()
        };
        Some(Self {
            read: client(|_| true)?,
            write: client(|status| matches!(status.as_u16(), 307 | 308))?,
            base_url: base_url.trim_end_matches('/').to_string(),
            auth: auth.map(str::to_string),
            mode,
            run_id: uuid::Uuid::new_v4().as_fields().0,
            counter: Arc::new(AtomicU64::new(seed % 1_024)),
            ledger: Arc::new(Mutex::new(Ledger::default())),
        })
    }

    fn ledger(&self) -> MutexGuard<'_, Ledger> {
        self.ledger.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A value no earlier call and no other run produced.
    pub(crate) fn nonce(&self) -> Nonce {
        Nonce {
            run: self.run_id,
            sequence: self.counter.fetch_add(1, Ordering::Relaxed),
        }
    }

    fn refusal(&self, req: &ConcreteRequest) -> Option<String> {
        let method = req.method.to_ascii_uppercase();
        if method == "GET" {
            return None;
        }
        if self.mode == DiffMode::Safe {
            return Some(format!("{method} is never sent in safe mode"));
        }
        let (path, _) = req.path_and_query();
        (method != "POST" && !self.ledger().owns(path))
            .then(|| format!("{method} {path} was not sent: this run did not create it"))
    }

    /// Send once, without pacing or retries.
    pub(crate) async fn send_once(&self, req: &ConcreteRequest) -> HttpObservation {
        if let Some(reason) = self.refusal(req) {
            return HttpObservation::failed(reason, true);
        }
        let client = if req.method.eq_ignore_ascii_case("GET") {
            &self.read
        } else {
            &self.write
        };
        exchange(client, &self.base_url, req).await
    }

    /// Send, waiting out a rate limit the server announces.
    pub(crate) async fn send(&self, req: &ConcreteRequest) -> HttpObservation {
        let mut attempt = 0u32;
        loop {
            let obs = self.send_once(req).await;
            let turned_away = obs.status == 429 || (obs.status == 503 && req.method == "GET");
            let Some(delay) = obs
                .retry_delay(attempt)
                .filter(|_| turned_away && attempt < 3)
            else {
                return obs;
            };
            tokio::time::sleep(delay).await;
            attempt += 1;
        }
    }

    pub(crate) fn request(
        &self,
        op: &DiscoveredOp,
        env: &PathEnv,
        body: Option<&JsonValue>,
    ) -> ConcreteRequest {
        let mut step = op.step(0);
        step.body = body.cloned();
        build_concrete_request(&step, env, self.auth.as_deref())
    }

    /// Record the items a collection already holds, so that none of them can
    /// later be mistaken for something this run created.
    async fn note_existing_items(&self, group: &CrudResourceGroup, collection: &str) {
        if self.ledger().listed.contains(collection) {
            return;
        }
        let Some(ref list_op) = group.list_op else {
            return;
        };
        let mut req =
            build_concrete_request(&list_op.step(0), &PathEnv::default(), self.auth.as_deref());
        let query = req.path_and_query().1.map(str::to_string);
        req.url = query.map_or_else(
            || collection.to_string(),
            |query| format!("{collection}?{query}"),
        );
        let obs = self.send(&req).await;
        let Some(items) = obs.json.as_ref().and_then(extract_list_items) else {
            return;
        };
        let paths: Vec<String> = items
            .iter()
            .filter_map(|item| group.id_of(item))
            .map(|id| item_path(collection, &id))
            .collect();
        let mut ledger = self.ledger();
        ledger.foreign.extend(paths);
        ledger.listed.insert(collection.to_string());
    }

    /// Send a creating `POST` and take ownership of the result when it is
    /// certain that it is new: it was not listed before, and the server either
    /// answered `201` or echoed values only this run could have sent.
    pub(crate) async fn create(
        &self,
        group: &CrudResourceGroup,
        req: ConcreteRequest,
        unique: &[(String, JsonValue)],
        paced: bool,
    ) -> Creation {
        let collection = req.path_and_query().0.to_string();
        self.note_existing_items(group, &collection).await;
        let observation = if paced {
            self.send(&req).await
        } else {
            self.send_once(&req).await
        };
        let mut owned = None;
        match observation.reply() {
            Reply::Applied | Reply::Accepted => {
                let id = group.created_id(&observation, &collection);
                let echoes = observation.record().is_some_and(|record| {
                    !unique.is_empty() && unique.iter().all(|(k, v)| record.get(k) == Some(v))
                });
                let mut ledger = self.ledger();
                match id {
                    Some(id) => {
                        let path = item_path(&collection, &id);
                        let is_new = !ledger.foreign.contains(&path)
                            && (observation.status == 201 || echoes);
                        if is_new {
                            if !ledger.created.iter().any(|c| c.path == path && c.live) {
                                ledger.created.push(Created {
                                    path: path.clone(),
                                    auth: header_of(&req, "authorization"),
                                    deletable: group.delete_op.is_some(),
                                    live: true,
                                });
                            }
                            owned = Some((id, path));
                        } else if !ledger.foreign.contains(&path) {
                            ledger.undeletable.push(format!(
                                "{path} (POST answered {}; nothing shows that it is new)",
                                observation.status
                            ));
                        }
                    }
                    None => ledger.undeletable.push(format!(
                        "an item of {collection} (POST answered {} without an identifier)",
                        observation.status
                    )),
                }
            }
            Reply::Unknown => {
                let note = format!(
                    "possibly an item of {collection} (POST: {})",
                    observation.summary()
                );
                self.ledger().undeletable.push(note);
            }
            _ => {}
        }
        Creation {
            request: req,
            observation,
            owned,
            unique: unique.to_vec(),
        }
    }

    /// Note that a resource is gone because a check deleted it.
    pub(crate) fn release(&self, path: &str) {
        for created in &mut self.ledger().created {
            if created.path == path {
                created.live = false;
            }
        }
    }

    /// Register something a request other than `POST` may have created.
    fn adopt(&self, path: &str, auth: Option<&str>) {
        self.ledger().created.push(Created {
            path: path.to_string(),
            auth: auth.map(str::to_string),
            deletable: true,
            live: true,
        });
    }

    /// Let writes through to a resource the caller named, without ever deleting it.
    pub(crate) fn allow_writes_to(&self, path: &str) {
        self.ledger().created.push(Created {
            path: path.to_string(),
            auth: None,
            deletable: false,
            live: false,
        });
    }

    pub(crate) fn mark(&self) -> usize {
        self.ledger().created.len()
    }

    /// Delete everything created since `mark`, newest first.
    pub(crate) async fn clean_up(&self, mark: usize) {
        let mut idx = self.mark();
        while idx > mark {
            idx -= 1;
            let entry = {
                let mut ledger = self.ledger();
                let Some(created) = ledger.created.get_mut(idx).filter(|c| c.live) else {
                    continue;
                };
                created.live = false;
                let (path, auth, deletable) = (
                    created.path.clone(),
                    created.auth.clone(),
                    created.deletable,
                );
                if !deletable {
                    ledger
                        .undeletable
                        .push(format!("{path} (the API declares no DELETE for it)"));
                    continue;
                }
                (path, auth)
            };
            let (path, auth) = entry;
            let mut req = ConcreteRequest::new("DELETE", path.clone());
            if let Some(token) = auth {
                req.headers.push(("authorization".to_string(), token));
            }
            let mut obs = self.send(&req).await;
            for attempt in 0..2u32 {
                if !matches!(obs.reply(), Reply::Refused | Reply::Unknown) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50 << attempt)).await;
                obs = self.send(&req).await;
            }
            if !matches!(
                obs.reply(),
                Reply::Applied | Reply::Accepted | Reply::Missing
            ) {
                self.ledger()
                    .leaked
                    .push(format!("{path} (DELETE: {})", obs.summary()));
            }
        }
    }

    /// Clean up everything and describe what could not be removed.
    pub(crate) async fn finish(&self, category: CheckCategory) -> Vec<CheckFinding> {
        self.clean_up(0).await;
        let (leaked, undeletable) = {
            let ledger = self.ledger();
            (ledger.leaked.clone(), ledger.undeletable.clone())
        };
        let left_behind = |code: &str, verdict, what: &str, paths: &[String]| CheckFinding {
            code: code.to_string(),
            rule: "sandbox-cleanup-incomplete".to_string(),
            category,
            severity: DiagnosticSeverity::Warning,
            verdict,
            subject: self.base_url.clone(),
            message: format!("{what}: {}", paths.join(", ")),
            location: Some(self.base_url.clone()),
            fix_hint: Some("Remove the listed resources by hand.".to_string()),
            counterexample: None,
        };
        let mut findings = Vec::new();
        if !leaked.is_empty() {
            findings.push(left_behind(
                "V083",
                FindingVerdict::Violated,
                "resources created by this run could not be deleted",
                &leaked,
            ));
        }
        if !undeletable.is_empty() {
            findings.push(left_behind(
                "U083",
                FindingVerdict::Unchecked,
                "this run may have left resources behind",
                &undeletable,
            ));
        }
        findings
    }
}

fn header_of(req: &ConcreteRequest, name: &str) -> Option<String> {
    req.headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.clone())
}

fn item_path(collection: &str, id: &str) -> String {
    format!(
        "{}/{}",
        collection.trim_end_matches('/'),
        urlencoding::encode(id)
    )
}

// ============================================================================
// Paths and Identifiers
// ============================================================================

/// Path parameter name to raw value.
pub(crate) type PathEnv = FxHashMap<String, String>;

fn param_name(segment: &str) -> Option<&str> {
    segment
        .strip_prefix('{')
        .and_then(|s| s.strip_suffix('}'))
        .or_else(|| segment.strip_prefix(':'))
}

/// `/orgs/{orgId}/projects` and `/orgs/{id}/projects` name the same collection.
fn canonical_path(template: &str) -> String {
    template
        .trim_end_matches('/')
        .split('/')
        .map(|segment| param_name(segment).map_or(segment, |_| "{}"))
        .collect::<Vec<_>>()
        .join("/")
}

/// Fill a path template, percent-encoding every value.
fn fill_path(template: &str, env: &PathEnv) -> String {
    template
        .split('/')
        .map(|segment| {
            if let Some(value) = param_name(segment).and_then(|name| env.get(name)) {
                return urlencoding::encode(value).into_owned();
            }
            let mut out = String::with_capacity(segment.len());
            let mut rest = segment;
            while let Some((before, after)) = rest.split_once('{') {
                out.push_str(before);
                let Some((name, tail)) = after.split_once('}') else {
                    out.push('{');
                    rest = after;
                    break;
                };
                if let Some(value) = env.get(name) {
                    out.push_str(&urlencoding::encode(value));
                } else {
                    out.push('{');
                    out.push_str(name);
                    out.push('}');
                }
                rest = tail;
            }
            out.push_str(rest);
            out
        })
        .collect::<Vec<_>>()
        .join("/")
}

fn normalized(name: &str) -> String {
    name.chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

/// `orders` -> `order`, `companies` -> `company`.
fn singular(word: &str) -> String {
    if let Some(stem) = word.strip_suffix("ies") {
        return format!("{stem}y");
    }
    ["sses", "xes", "ches", "shes"]
        .iter()
        .find(|suffix| word.ends_with(**suffix))
        .and_then(|_| word.strip_suffix("es"))
        .or_else(|| word.strip_suffix('s').filter(|stem| !stem.ends_with('s')))
        .unwrap_or(word)
        .to_string()
}

/// A resource's identifier, by the name its item path gives it or one that
/// says so itself. A lone `customerId` on an order is the customer's, and
/// using it to address the order could hit somebody else's record.
fn identifier_in(
    record: &JsonMap<String, JsonValue>,
    collection: &str,
    param: &str,
) -> Option<String> {
    let noun = collection
        .rsplit('/')
        .find(|s| !s.is_empty() && param_name(s).is_none())
        .map_or_default(|s| singular(&normalized(s)));
    let candidates = [
        normalized(param),
        format!("{noun}id"),
        "id".to_string(),
        "uuid".to_string(),
        "key".to_string(),
    ];
    candidates.iter().find_map(|wanted| {
        record
            .iter()
            .filter(|(name, _)| normalized(name) == *wanted)
            .find_map(|(_, value)| scalar_text(value).filter(|text| !text.is_empty()))
    })
}

fn scalar_text(v: &JsonValue) -> Option<String> {
    match v {
        JsonValue::String(s) => Some(s.clone()),
        JsonValue::Number(n) => Some(n.to_string()),
        _ => None,
    }
}

/// Identifiers read from live collections, keyed by canonical collection path.
#[derive(Default)]
struct KnownIds(FxHashMap<String, String>);

impl KnownIds {
    fn record(&mut self, collection: &str, id: String) {
        self.0.entry(canonical_path(collection)).or_insert(id);
    }

    /// Values for every parameter of `op`, or the first one nobody knows.
    fn resolve(&self, op: &DiscoveredOp) -> Result<PathEnv, String> {
        let mut env = PathEnv::default();
        for (prefix, name) in op.params_with_prefix() {
            let value = self
                .0
                .get(&canonical_path(&prefix))
                .cloned()
                .or_else(|| op.declared_example(&name))
                .ok_or_else(|| format!("no existing value is known for path parameter `{name}`"))?;
            env.insert(name, value);
        }
        Ok(env)
    }
}

// ============================================================================
// Request Bodies Generated From the Specification
// ============================================================================

#[derive(Debug, Clone, Copy)]
pub(crate) struct Nonce {
    run: u32,
    sequence: u64,
}

impl Nonce {
    fn spread(self) -> u64 {
        SplitMix64::new((u64::from(self.run) << 32) ^ self.sequence).next_u64()
    }

    fn text(self) -> String {
        format!("fm{:08x}{:04x}", self.run, self.sequence)
    }
}

#[derive(Debug, Clone)]
enum FieldValues {
    /// Too few values to be unique; cycled through.
    Listed(Vec<JsonValue>),
    Text {
        min: usize,
        max: Option<usize>,
    },
    Email,
    Uuid,
    Uri,
    Integer {
        min: i64,
        count: u64,
        step: i64,
    },
}

impl FieldValues {
    /// Whether two values are practically never equal, also across runs.
    fn is_unique(&self) -> bool {
        match self {
            Self::Listed(_) => false,
            Self::Text { max, .. } => max.is_none_or(|max| max >= 8),
            Self::Email | Self::Uuid | Self::Uri => true,
            Self::Integer { count, .. } => *count >= 1_000_000,
        }
    }

    fn at(&self, nonce: Nonce) -> JsonValue {
        match self {
            Self::Listed(values) => {
                let len = u64::try_from(values.len()).unwrap_or(1).max(1);
                usize::try_from(nonce.sequence % len)
                    .ok()
                    .and_then(|idx| values.get(idx))
                    .cloned()
                    .unwrap_or(JsonValue::Null)
            }
            Self::Text { min, max } => {
                let mut text = nonce.text();
                if let Some(excess) = max.and_then(|max| text.len().checked_sub(max)) {
                    text = text.chars().skip(excess).collect();
                }
                while text.len() < *min {
                    text.push('x');
                }
                JsonValue::String(text)
            }
            Self::Email => JsonValue::String(format!("{}@example.com", nonce.text())),
            Self::Uuid => JsonValue::String(format!(
                "{:08x}-0000-4000-8000-{:012x}",
                nonce.run,
                nonce.sequence & 0xffff_ffff_ffff
            )),
            Self::Uri => JsonValue::String(format!("https://example.com/{}", nonce.text())),
            Self::Integer { min, count, step } => {
                let offset = if *count >= 1_000_000 {
                    nonce.spread() % count
                } else {
                    nonce.sequence % (*count).max(1)
                };
                let offset = i64::try_from(offset).unwrap_or(0).saturating_mul(*step);
                JsonValue::from(min.saturating_add(offset))
            }
        }
    }
}

/// How to build bodies one operation accepts, and which of their fields can be
/// given a new value each time.
#[derive(Clone)]
pub(crate) struct BodyPlan {
    base: JsonValue,
    fields: Vec<(String, FieldValues)>,
    contract: Option<(Arc<ContractValidator>, SchemaRef)>,
}

impl BodyPlan {
    /// `Ok(None)` when the operation takes no body.
    pub(crate) fn for_op(op: &DiscoveredOp, max_states: usize) -> Result<Option<Self>, String> {
        let (Some(operation), Some(validator)) = (&op.operation, &op.validator) else {
            let text = || FieldValues::Text { min: 0, max: None };
            return Ok(Some(Self {
                base: json!({ "name": "ferrimock-probe", "value": "probe" }),
                fields: vec![("name".to_string(), text()), ("value".to_string(), text())],
                contract: None,
            }));
        };
        let media = operation
            .request_content_types
            .iter()
            .find(|m| m.media_type.to_ascii_lowercase().contains("json"));
        let schema = match (media, &operation.request_body) {
            (Some(media), body) => media.schema.as_ref().or(body.as_ref()),
            (None, Some(body)) if operation.request_content_types.is_empty() => Some(body),
            (None, None) if operation.request_content_types.is_empty() => return Ok(None),
            (None, _) => return Err(format!("{} takes no JSON body", op.label())),
        };
        let Some(schema) = schema else {
            return Ok(Some(Self {
                base: json!({}),
                fields: Vec::new(),
                contract: None,
            }));
        };

        let accepts = |value: &JsonValue| {
            validator
                .validate_value(schema, value, ValidationDirection::Request)
                .is_empty()
        };
        let book = &validator.table().schemas;
        let node = book.effective(schema);
        let mut candidates: Vec<JsonValue> = node.as_deref().map_or_default(|n| n.examples.clone());
        let witness = SchemaExpr::from_schema_ref(schema, book)
            .ok()
            .and_then(|expr| generate_witness(&expr, max_states).ok().flatten());
        if let Some(mut witness) = witness {
            if let (Some(obj), Some(node)) = (witness.as_object_mut(), node.as_deref()) {
                obj.retain(|name, _| {
                    node.property(name)
                        .is_none_or(|p| !is_read_only(book, &p.schema))
                });
                let plain = JsonValue::Object(obj.clone());
                for prop in &node.properties {
                    if let Some(example) = book
                        .effective(&prop.schema)
                        .and_then(|n| n.examples.first().cloned())
                        && obj.contains_key(prop.name.as_str())
                    {
                        obj.insert(prop.name.to_string(), example);
                    }
                }
                candidates.push(JsonValue::Object(obj.clone()));
                candidates.push(plain);
            } else {
                candidates.push(witness);
            }
        }
        let base = candidates
            .into_iter()
            .find(accepts)
            .ok_or_else(|| format!("no valid body could be generated for {}", op.label()))?;

        let mut plan = Self {
            base,
            fields: Vec::new(),
            contract: Some((Arc::clone(validator), schema.clone())),
        };
        if let Some(node) = node {
            plan.find_variable_fields(&node, book);
        }
        Ok(Some(plan))
    }

    fn find_variable_fields(&mut self, node: &SchemaNode, book: &SchemaBook) {
        let present = |plan: &Self, name: &str| plan.base.get(name).is_some();
        let (given, optional): (Vec<&Property>, Vec<&Property>) = node
            .properties
            .iter()
            .filter(|p| !is_read_only(book, &p.schema))
            .partition(|p| present(self, p.name.as_str()));
        for (prop, needed) in given
            .into_iter()
            .map(|p| (p, true))
            .chain(optional.into_iter().map(|p| (p, false)))
        {
            if !needed && self.varies() {
                break;
            }
            let Some(values) = book
                .effective(&prop.schema)
                .and_then(|node| values_for(&node))
            else {
                continue;
            };
            let samples = [0u64, 1, 2, 977].map(|sequence| {
                values.at(Nonce {
                    run: 0x5a5a_5a5a,
                    sequence,
                })
            });
            let all_valid = samples.iter().all(|value| {
                let mut candidate = self.base.clone();
                if let Some(obj) = candidate.as_object_mut() {
                    obj.insert(prop.name.to_string(), value.clone());
                }
                !self.is_invalid(&candidate)
            });
            if all_valid && samples.first() != samples.get(1) {
                self.fields.push((prop.name.to_string(), values));
            }
        }
    }

    pub(crate) fn varies(&self) -> bool {
        !self.fields.is_empty()
    }

    /// Whether any two bodies of this plan differ.
    pub(crate) fn is_unique(&self) -> bool {
        self.fields.iter().any(|(_, values)| values.is_unique())
    }

    /// The body closest to what the document shows as an example.
    pub(crate) const fn example(&self) -> &JsonValue {
        &self.base
    }

    /// A body, and the values in it that are particular to it.
    pub(crate) fn body(&self, nonce: Nonce) -> (JsonValue, Vec<(String, JsonValue)>) {
        let mut body = self.base.clone();
        let varied: Vec<(String, JsonValue)> = self
            .fields
            .iter()
            .map(|(name, values)| (name.clone(), values.at(nonce)))
            .collect();
        if let Some(obj) = body.as_object_mut() {
            obj.extend(varied.iter().cloned());
        }
        (body, varied)
    }

    /// The values that no record created by anyone else can hold.
    pub(crate) fn unique_values(&self, varied: &[(String, JsonValue)]) -> Vec<(String, JsonValue)> {
        self.fields
            .iter()
            .zip(varied)
            .filter(|((_, values), _)| values.is_unique())
            .map(|(_, pair)| pair.clone())
            .collect()
    }

    /// Give up on varying fields after the server refused a varied body.
    fn fix_fields(&mut self) {
        self.fields.clear();
    }

    /// Whether the specification rules `body` out.
    fn is_invalid(&self, body: &JsonValue) -> bool {
        self.contract.as_ref().is_some_and(|(validator, schema)| {
            !validator
                .validate_value(schema, body, ValidationDirection::Request)
                .is_empty()
        })
    }
}

fn is_read_only(book: &SchemaBook, schema: &SchemaRef) -> bool {
    book.resolve(schema).is_some_and(|node| {
        node.validation.as_deref().is_some_and(|v| v.read_only)
            || node.all_of.iter().any(|member| {
                book.resolve(member)
                    .and_then(|n| n.validation.as_deref().map(|v| v.read_only))
                    .unwrap_or(false)
            })
    })
}

fn values_for(node: &SchemaNode) -> Option<FieldValues> {
    let rules = node.validation.as_deref();
    if rules.is_some_and(|r| r.const_value.is_some() || r.not.is_some()) {
        return None;
    }
    let listed = rules
        .and_then(|r| r.enum_values.clone())
        .unwrap_or_else(|| {
            node.enum_values
                .iter()
                .map(|v| JsonValue::String(v.to_string()))
                .collect()
        });
    if !listed.is_empty() {
        return Some(FieldValues::Listed(listed));
    }
    match node.effective_kind() {
        SchemaKind::Boolean => Some(FieldValues::Listed(vec![json!(false), json!(true)])),
        SchemaKind::String => {
            if node.constraints.pattern.is_some() || rules.is_some_and(|r| r.pattern.is_some()) {
                return None;
            }
            match node
                .format
                .as_deref()
                .or(node.constraints.format.as_deref())
            {
                None | Some("password") => Some(FieldValues::Text {
                    min: node.constraints.min_length.unwrap_or(0),
                    max: node.constraints.max_length,
                }),
                Some("email" | "idn-email") => Some(FieldValues::Email),
                Some("uuid") => Some(FieldValues::Uuid),
                Some("uri" | "url" | "iri") => Some(FieldValues::Uri),
                Some(_) => None,
            }
        }
        SchemaKind::Integer | SchemaKind::Number => integer_values(node, rules),
        SchemaKind::Array | SchemaKind::Object | SchemaKind::Any => None,
    }
}

fn integer_values(node: &SchemaNode, rules: Option<&ValidationRules>) -> Option<FieldValues> {
    let step = match rules.and_then(|r| r.multiple_of) {
        None => 1i64,
        Some(by) if by >= 1.0 && by.fract() == 0.0 => format!("{by:.0}").parse().ok()?,
        Some(_) => return None,
    };
    let whole = |value: f64| format!("{value:.0}").parse::<i64>().ok();
    let bound = |inclusive: Option<f64>, exclusive: Option<f64>, loose: Option<f64>| {
        inclusive.or(exclusive).or(loose)
    };
    let low = bound(
        rules.and_then(|r| r.minimum),
        rules.and_then(|r| r.exclusive_minimum),
        node.constraints.min,
    );
    let high = bound(
        rules.and_then(|r| r.maximum),
        rules.and_then(|r| r.exclusive_maximum),
        node.constraints.max,
    );
    let strict_low = i64::from(rules.is_some_and(|r| r.exclusive_minimum.is_some()));
    let strict_high = i64::from(rules.is_some_and(|r| r.exclusive_maximum.is_some()));
    let max = high.map_or(Some(i64::MAX), |v| whole(v.floor()))? - strict_high;
    let min = match low {
        Some(v) => whole(v.ceil())?.saturating_add(strict_low),
        None => max.min(1),
    };
    let min = min
        .checked_add((step - min.rem_euclid(step)) % step)
        .filter(|min| *min <= max)?;
    // Small enough for a 32-bit column and for a JavaScript number.
    let ceiling = max.min(
        min.saturating_add(2_000_000_000)
            .min(i64::from(i32::MAX).max(min)),
    );
    let count = u64::try_from((ceiling - min) / step)
        .ok()?
        .saturating_add(1);
    (count > 1).then_some(FieldValues::Integer { min, count, step })
}

// ============================================================================
// Endpoint & Operation Discovery
// ============================================================================

#[derive(Clone)]
pub(crate) struct DiscoveredOp {
    pub(crate) method: Method,
    /// Template used to build requests. Inside a [`CrudResourceGroup`] every
    /// operation uses the group's parameter names.
    path_template: String,
    /// The path as the specification writes it.
    declared_path: String,
    operation: Option<Operation>,
    validator: Option<Arc<ContractValidator>>,
}

impl DiscoveredOp {
    /// An operation nobody declared, for targets without a specification.
    pub(crate) fn guessed(method: Method, path: &str) -> Self {
        Self {
            method,
            path_template: path.to_string(),
            declared_path: path.to_string(),
            operation: None,
            validator: None,
        }
    }

    pub(crate) fn path(&self) -> &str {
        &self.path_template
    }

    pub(crate) fn label(&self) -> String {
        format!("{} {}", self.method, self.declared_path)
    }

    /// Parent collection path if this operation addresses an item (e.g. `/items/{id}` -> `/items`).
    fn parent_collection(&self) -> Option<String> {
        let (parent, last) = self.path_template.trim_end_matches('/').rsplit_once('/')?;
        param_name(last)?;
        Some(if parent.is_empty() {
            "/".to_string()
        } else {
            parent.to_string()
        })
    }

    /// Every path parameter with the path that precedes it.
    fn params_with_prefix(&self) -> Vec<(String, String)> {
        params_with_prefix(&self.path_template)
    }

    fn query_params(&self) -> impl Iterator<Item = &Parameter> {
        self.operation
            .iter()
            .flat_map(|op| &op.parameters)
            .filter(|p| p.location == ParamIn::Query)
    }

    /// A value the specification itself offers for a path parameter.
    fn declared_example(&self, name: &str) -> Option<String> {
        let schema = self.operation.as_ref()?.parameter(name)?.schema.as_ref()?;
        let node = self.validator.as_ref()?.table().schemas.effective(schema)?;
        node.examples.iter().find_map(scalar_text)
    }

    /// Name of the header the specification declares for idempotency keys.
    pub(crate) fn idempotency_header(&self) -> Option<&str> {
        self.operation
            .as_ref()?
            .parameters
            .iter()
            .find(|p| {
                p.location == ParamIn::Header && normalized(&p.name).ends_with("idempotencykey")
            })
            .map(|p| p.name.as_str())
    }

    /// Whether the specification lets anyone call this without credentials.
    fn is_public(&self) -> bool {
        self.operation
            .as_ref()
            .and_then(|op| op.extensions.get("security"))
            .and_then(JsonValue::as_array)
            .is_some_and(|alternatives| {
                alternatives.is_empty()
                    || alternatives
                        .iter()
                        .any(|a| a.as_object().is_some_and(JsonMap::is_empty))
            })
    }

    /// A step for this operation with the parameters it cannot do without.
    fn step(&self, id: usize) -> SymbolicStep {
        let mut step = SymbolicStep::new(id, self.method.as_str(), &self.path_template);
        let (Some(operation), Some(validator)) = (&self.operation, &self.validator) else {
            return step;
        };
        let book = &validator.table().schemas;
        for param in operation.parameters.iter().filter(|p| p.required) {
            let name = param.name.to_string();
            let is_managed = matches!(
                normalized(&name).as_str(),
                "authorization" | "ifmatch" | "ifnonematch" | "contenttype" | "accept"
            ) || normalized(&name).ends_with("idempotencykey");
            let value = param.schema.as_ref().and_then(|schema| {
                let example = book
                    .effective(schema)
                    .and_then(|n| n.examples.iter().find_map(scalar_text));
                example.or_else(|| {
                    let expr = SchemaExpr::from_schema_ref(schema, book).ok()?;
                    query_text(&generate_witness(&expr, 4_096).ok()??)
                })
            });
            match (param.location, value) {
                (ParamIn::Query, Some(value)) => step.query.push((name, value)),
                (ParamIn::Header, Some(value)) if !is_managed => step.headers.push((name, value)),
                _ => {}
            }
        }
        step
    }

    fn success_schema(&self, status: u16) -> SchemaCursor<'_> {
        let (Some(operation), Some(validator)) = (&self.operation, &self.validator) else {
            return SchemaCursor::Undeclared;
        };
        let schema = operation.response_for_status(status).and_then(|r| {
            r.content
                .iter()
                .find(|m| m.media_type.to_ascii_lowercase().contains("json"))
                .and_then(|m| m.schema.clone())
                .or_else(|| r.schema.clone())
        });
        schema.map_or(SchemaCursor::Undeclared, |schema| {
            SchemaCursor::At(validator, schema)
        })
    }
}

fn params_with_prefix(template: &str) -> Vec<(String, String)> {
    let mut prefix = String::new();
    let mut params = Vec::new();
    for segment in template.split('/').filter(|s| !s.is_empty()) {
        if let Some(name) = param_name(segment) {
            params.push((prefix.clone(), name.to_string()));
        }
        prefix.push('/');
        prefix.push_str(segment);
    }
    params
}

fn query_text(v: &JsonValue) -> Option<String> {
    match v {
        JsonValue::Bool(b) => Some(b.to_string()),
        other => scalar_text(other),
    }
}

#[derive(Clone)]
pub(crate) struct CrudResourceGroup {
    pub(crate) collection_path: String,
    pub(crate) list_op: Option<DiscoveredOp>,
    pub(crate) create_op: Option<DiscoveredOp>,
    pub(crate) get_op: Option<DiscoveredOp>,
    pub(crate) update_op: Option<DiscoveredOp>,
    pub(crate) delete_op: Option<DiscoveredOp>,
    pub(crate) id_param_name: String,
}

impl CrudResourceGroup {
    fn new(collection_path: String) -> Self {
        Self {
            collection_path,
            list_op: None,
            create_op: None,
            get_op: None,
            update_op: None,
            delete_op: None,
            id_param_name: "id".to_string(),
        }
    }

    /// A conventional REST resource, for targets without a specification.
    pub(crate) fn guessed(collection: &str) -> Self {
        let item = format!("{}/{{id}}", collection.trim_end_matches('/'));
        Self {
            list_op: Some(DiscoveredOp::guessed(Method::GET, collection)),
            create_op: Some(DiscoveredOp::guessed(Method::POST, collection)),
            get_op: Some(DiscoveredOp::guessed(Method::GET, &item)),
            update_op: Some(DiscoveredOp::guessed(Method::PUT, &item)),
            delete_op: Some(DiscoveredOp::guessed(Method::DELETE, &item)),
            ..Self::new(collection.to_string())
        }
    }

    fn has_item_operation(&self) -> bool {
        self.get_op.is_some() || self.update_op.is_some() || self.delete_op.is_some()
    }

    pub(crate) fn operations(&self) -> impl Iterator<Item = &DiscoveredOp> {
        [
            &self.list_op,
            &self.create_op,
            &self.get_op,
            &self.update_op,
            &self.delete_op,
        ]
        .into_iter()
        .flatten()
    }

    fn id_of(&self, item: &JsonValue) -> Option<String> {
        identifier_in(
            unwrap_envelope(item)?,
            &self.collection_path,
            &self.id_param_name,
        )
    }

    /// The identifier a creating response names: a `Location` directly below
    /// the collection is authoritative, the body comes second.
    pub(crate) fn created_id(&self, obs: &HttpObservation, collection: &str) -> Option<String> {
        let from_location = obs.headers.get("location").and_then(|location| {
            let target = ConcreteRequest::new("GET", location.as_str());
            let (parent, last) = target
                .path_and_query()
                .0
                .trim_end_matches('/')
                .rsplit_once('/')?;
            if last.is_empty() || !parent.ends_with(collection.trim_end_matches('/')) {
                return None;
            }
            urlencoding::decode(last).ok().map(Cow::into_owned)
        });
        from_location.or_else(|| self.id_of(obs.json.as_ref()?))
    }
}

fn discover_operations(
    registry: &MockRegistry,
    tables: &[Arc<OperationTable>],
) -> (Vec<DiscoveredOp>, Vec<String>) {
    let mut ops = operations_from_tables(tables);
    let mut patterns = Vec::new();
    for mock in registry.get_enabled_mocks() {
        collect_mock_endpoints(&mock, &mut ops, &mut patterns);
    }
    (ops, patterns)
}

pub(crate) fn operations_from_tables(tables: &[Arc<OperationTable>]) -> Vec<DiscoveredOp> {
    let mut ops = Vec::new();
    let mut seen: FxHashSet<(Method, String)> = FxHashSet::default();
    for table in tables {
        let validator = Arc::new(ContractValidator::new(Arc::clone(table)));
        for op in &table.operations {
            let path = normalize_path(op.path.as_str());
            if seen.insert((op.method.clone(), path.clone())) {
                ops.push(DiscoveredOp {
                    method: op.method.clone(),
                    path_template: path.clone(),
                    declared_path: path,
                    operation: Some(op.clone()),
                    validator: Some(Arc::clone(&validator)),
                });
            }
        }
    }
    ops
}

/// Add the endpoints only a mock knows about. A pattern stands for paths whose
/// real identifiers nobody knows, so unless a declared operation covers it, it
/// is reported in `patterns` rather than probed with a made-up path.
fn collect_mock_endpoints(
    mock: &MockDefinition,
    ops: &mut Vec<DiscoveredOp>,
    patterns: &mut Vec<String>,
) {
    let methods: Vec<Method> = if mock.request.methods.is_empty() {
        vec![Method::GET]
    } else {
        mock.request.methods.iter().cloned().collect()
    };

    for pattern in &mock.request.url_patterns {
        let (sample, concrete) = match pattern {
            UrlPattern::Exact(s) => (Some(s.clone()), true),
            UrlPattern::Prefix(p) if !p.is_empty() => (Some(p.clone()), false),
            UrlPattern::Regex(re) => (
                Sfa::from_regex(re.as_str(), 4_096)
                    .ok()
                    .and_then(|sfa| sfa.shortest_witness()),
                false,
            ),
            _ => (None, false),
        };
        let path = sample
            .as_deref()
            .map(|s| normalize_path(s.split('?').next().unwrap_or(s)));
        for method in &methods {
            let declared = path.as_deref().is_some_and(|path| {
                ops.iter()
                    .any(|op| op.method == *method && template_matches(&op.path_template, path))
            });
            match path {
                _ if declared => {}
                Some(ref path) if concrete => ops.push(DiscoveredOp::guessed(method.clone(), path)),
                _ if *method == Method::GET => patterns.push(mock.id.to_string()),
                _ => {}
            }
        }
    }
}

fn template_matches(template: &str, path: &str) -> bool {
    let segments = |s: &str| {
        s.split('/')
            .filter(|seg| !seg.is_empty())
            .map(str::to_string)
            .collect::<Vec<_>>()
    };
    let (template, path) = (segments(template), segments(path));
    template.len() == path.len()
        && template
            .iter()
            .zip(&path)
            .all(|(t, p)| param_name(t).is_some() || t == p)
}

pub(crate) fn group_crud_resources(ops: &[DiscoveredOp]) -> Vec<CrudResourceGroup> {
    let mut groups: BTreeMap<String, CrudResourceGroup> = BTreeMap::new();

    for op in ops {
        let item_of = op.parent_collection();
        let collection = item_of
            .clone()
            .unwrap_or_else(|| op.path_template.trim_end_matches('/').to_string());
        let group = groups
            .entry(canonical_path(&collection))
            .or_insert_with(|| CrudResourceGroup::new(collection));
        let slot = if item_of.is_some() {
            if let Some((_, name)) = op.params_with_prefix().pop()
                && group.id_param_name == "id"
            {
                group.id_param_name = name;
            }
            match op.method {
                Method::GET => &mut group.get_op,
                Method::PUT | Method::PATCH => &mut group.update_op,
                Method::DELETE => &mut group.delete_op,
                _ => continue,
            }
        } else {
            match op.method {
                Method::GET => &mut group.list_op,
                Method::POST => &mut group.create_op,
                _ => continue,
            }
        };
        if slot.is_none() || (op.method == Method::PUT && item_of.is_some()) {
            *slot = Some(op.clone());
        }
    }

    // Paths may name the same parameter differently from one operation to the
    // next; within a group they all use the collection's names.
    let mut groups: Vec<CrudResourceGroup> = groups.into_values().collect();
    for group in &mut groups {
        let item = format!(
            "{}/{{{}}}",
            group.collection_path.trim_end_matches('/'),
            group.id_param_name
        );
        for op in [
            &mut group.get_op,
            &mut group.update_op,
            &mut group.delete_op,
        ]
        .into_iter()
        .flatten()
        {
            op.path_template.clone_from(&item);
        }
        for op in [&mut group.list_op, &mut group.create_op]
            .into_iter()
            .flatten()
        {
            op.path_template.clone_from(&group.collection_path);
        }
    }
    // Parents before their children.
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

fn normalize_path(path: &str) -> String {
    if path.starts_with('/') {
        path.to_string()
    } else {
        format!("/{path}")
    }
}

/// Give every parent of `group` a live instance, creating it when the API can,
/// so that a nested resource is never tested below something that is gone.
async fn live_parents(
    session: &LiveSession,
    groups: &[CrudResourceGroup],
    group: &CrudResourceGroup,
    known: &KnownIds,
    max_states: usize,
) -> Result<PathEnv, String> {
    let mut env = PathEnv::default();
    let mut all_known = true;
    let probe = group.operations().next();
    for (prefix, name) in params_with_prefix(&group.collection_path) {
        let parent = groups
            .iter()
            .find(|g| canonical_path(&g.collection_path) == canonical_path(&prefix));
        let mut failure = None;
        if let Some(parent) = parent
            && let Some(ref create_op) = parent.create_op
            && parent.has_item_operation()
        {
            // The parent's own template may use other names for the same position.
            let parent_env: PathEnv = params_with_prefix(&parent.collection_path)
                .into_iter()
                .zip(params_with_prefix(&prefix))
                .filter_map(|((_, theirs), (_, ours))| Some((theirs, env.get(&ours)?.clone())))
                .collect();
            match BodyPlan::for_op(create_op, max_states) {
                Ok(mut plan) => {
                    let made =
                        create_resource(session, parent, &parent_env, plan.as_mut(), None).await;
                    if let Some((id, _)) = made.owned {
                        env.insert(name, id);
                        all_known = false;
                        continue;
                    }
                    failure = Some(made.problem());
                }
                Err(reason) => failure = Some(reason),
            }
        }
        let value = known
            .0
            .get(&canonical_path(&prefix))
            .filter(|_| all_known)
            .cloned()
            .or_else(|| probe?.declared_example(&name));
        let Some(value) = value else {
            return Err(failure.unwrap_or_else(|| {
                format!("no live parent is available for path parameter `{name}`")
            }));
        };
        env.insert(name, value);
    }
    Ok(env)
}

/// Parents for a caller that has not listed anything.
pub(crate) async fn fresh_parents(
    session: &LiveSession,
    groups: &[CrudResourceGroup],
    group: &CrudResourceGroup,
    max_states: usize,
) -> Result<PathEnv, String> {
    live_parents(session, groups, group, &KnownIds::default(), max_states).await
}

/// Create one instance of `group`. When the server refuses a body whose fields
/// were varied, fall back to the plain one the specification led to.
pub(crate) async fn create_resource(
    session: &LiveSession,
    group: &CrudResourceGroup,
    parents: &PathEnv,
    mut plan: Option<&mut BodyPlan>,
    header: Option<(&str, &str)>,
) -> Creation {
    let Some(ref op) = group.create_op else {
        return Creation {
            request: ConcreteRequest::new("POST", group.collection_path.clone()),
            observation: HttpObservation::failed("no POST is declared".to_string(), true),
            owned: None,
            unique: Vec::new(),
        };
    };
    loop {
        let (body, varied) = plan
            .as_deref()
            .map(|plan| plan.body(session.nonce()))
            .unzip();
        let unique = plan
            .as_deref()
            .zip(varied.as_deref())
            .map_or_default(|(plan, varied)| plan.unique_values(varied));
        let mut req = session.request(op, parents, body.as_ref());
        if let Some((name, value)) = header {
            req.headers.push((name.to_string(), value.to_string()));
        }
        let made = session.create(group, req, &unique, true).await;
        if made.observation.reply() == Reply::Rejected
            && let Some(plan) = plan.as_deref_mut()
            && plan.varies()
        {
            plan.fix_fields();
            continue;
        }
        return made;
    }
}

// ============================================================================
// Request Building & In-Process Mock Execution
// ============================================================================

fn build_concrete_request(
    step: &SymbolicStep,
    env: &PathEnv,
    auth_override: Option<&str>,
) -> ConcreteRequest {
    let path = fill_path(&step.path_template, env);
    let url = if step.query.is_empty() {
        path
    } else {
        let qs: Vec<String> = step
            .query
            .iter()
            .map(|(k, v)| format!("{}={}", urlencoding::encode(k), urlencoding::encode(v)))
            .collect();
        format!("{path}?{}", qs.join("&"))
    };

    let mut headers = step.headers.clone();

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
                ..HttpObservation::default()
            })
        }
        _ => None,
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

/// What the specification says about the value being compared.
#[derive(Clone)]
enum SchemaCursor<'a> {
    /// Nothing: every structural difference is drift.
    Undeclared,
    At(&'a ContractValidator, SchemaRef),
    /// Declared through a construct the diff does not follow (a union, a map).
    Opaque,
}

impl SchemaCursor<'_> {
    fn property(&self, name: &str) -> (Self, bool) {
        let Self::At(validator, schema) = self else {
            return (self.clone(), matches!(self, Self::Opaque));
        };
        let Some(node) = validator.table().schemas.effective(schema) else {
            return (Self::Opaque, true);
        };
        if let Some(prop) = node.property(name) {
            let required = prop.required
                || node
                    .validation
                    .as_deref()
                    .is_some_and(|v| v.required.iter().any(|r| r == name));
            return (Self::At(validator, prop.schema.clone()), !required);
        }
        if !node.one_of.is_empty() || node.properties.is_empty() {
            (Self::Opaque, true)
        } else {
            (Self::Undeclared, false)
        }
    }

    fn items(&self) -> Self {
        let Self::At(validator, schema) = self else {
            return self.clone();
        };
        validator
            .table()
            .schemas
            .effective(schema)
            .and_then(|node| node.items.clone())
            .map_or(Self::Opaque, |items| Self::At(validator, items))
    }

    /// Whether the specification explicitly allows `value` here.
    fn allows(&self, value: &JsonValue) -> bool {
        match self {
            Self::Undeclared => false,
            Self::Opaque => true,
            Self::At(validator, schema) => validator
                .validate_value(schema, value, ValidationDirection::Response)
                .is_empty(),
        }
    }
}

/// Values that legitimately differ between the mock and the live server.
struct DiffContext<'a> {
    detector: &'a TypeDetector,
    bound: &'a FxHashSet<String>,
}

fn diff_mock_vs_live_json(
    pointer: &str,
    field_name: &str,
    mock_val: &JsonValue,
    live_val: &JsonValue,
    schema: &SchemaCursor<'_>,
    ctx: &DiffContext<'_>,
    out: &mut Vec<StructuralDrift>,
) {
    if mock_val == live_val {
        return;
    }
    let mut drift = |pointer: String, kind, detail| {
        out.push(StructuralDrift {
            pointer,
            kind,
            detail,
        });
    };

    match (mock_val, live_val) {
        (JsonValue::Null, _) if !schema.allows(&JsonValue::Null) => drift(
            display_ptr(pointer),
            DriftKind::StaleSchema,
            format!(
                "field `{}` is null in mock but non-null ({}) in live response",
                display_ptr(pointer),
                json_type_name(live_val)
            ),
        ),
        (_, JsonValue::Null) if !schema.allows(&JsonValue::Null) => drift(
            display_ptr(pointer),
            DriftKind::Breaking,
            format!(
                "field `{}` was {} in mock but became null in live response",
                display_ptr(pointer),
                json_type_name(mock_val)
            ),
        ),
        (JsonValue::Null, _) | (_, JsonValue::Null) => {}
        (JsonValue::Object(m_obj), JsonValue::Object(l_obj)) => {
            let all_keys: BTreeSet<&String> = m_obj.keys().chain(l_obj.keys()).collect();
            for key in all_keys {
                let child_ptr = format!("{pointer}/{}", escape_ptr(key));
                let (child_schema, optional) = schema.property(key);
                match (m_obj.get(key), l_obj.get(key)) {
                    (Some(mv), Some(lv)) => {
                        diff_mock_vs_live_json(&child_ptr, key, mv, lv, &child_schema, ctx, out);
                    }
                    (Some(_), None) if !optional => out.push(StructuralDrift {
                        kind: DriftKind::Breaking,
                        detail: format!(
                            "provider removed field `{child_ptr}` present in mock response"
                        ),
                        pointer: child_ptr,
                    }),
                    (None, Some(_)) if !optional => out.push(StructuralDrift {
                        kind: DriftKind::StaleSchema,
                        detail: format!(
                            "live response added field `{child_ptr}` missing from mock"
                        ),
                        pointer: child_ptr,
                    }),
                    _ => {}
                }
            }
        }
        (JsonValue::Array(m_arr), JsonValue::Array(l_arr)) => {
            // Inspect up to 5 representative elements to catch schema/type drift
            // occurring past element `[0]` while tolerating differing list lengths.
            if let Some(m_fallback) = m_arr.first() {
                let item_schema = schema.items();
                for (idx, l_elem) in l_arr.iter().take(5).enumerate() {
                    diff_mock_vs_live_json(
                        &format!("{pointer}/{idx}"),
                        field_name,
                        m_arr.get(idx).unwrap_or(m_fallback),
                        l_elem,
                        &item_schema,
                        ctx,
                        out,
                    );
                }
            }
        }
        (JsonValue::String(_), JsonValue::String(_))
        | (JsonValue::Number(_), JsonValue::Number(_))
        | (JsonValue::Bool(_), JsonValue::Bool(_)) => {
            // Suppress genuinely volatile fields (bound IDs, UUIDs, ISO-8601 timestamps,
            // etags, request_ids, etc.); surface non-volatile primitive value drift!
            if !is_volatile_same_kind(ctx.detector, field_name, mock_val, live_val, ctx.bound) {
                drift(
                    display_ptr(pointer),
                    DriftKind::ValueDrift,
                    format!(
                        "non-volatile value drift at `{}`: mock={mock_val} vs live={live_val}",
                        display_ptr(pointer),
                    ),
                );
            }
        }
        _ if schema.allows(live_val) => {}
        _ => drift(
            display_ptr(pointer),
            DriftKind::Breaking,
            format!(
                "provider changed type at `{}` from `{}` (mock) to `{}` (live)",
                display_ptr(pointer),
                json_type_name(mock_val),
                json_type_name(live_val)
            ),
        ),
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
// Negative Payloads (ST201)
// ============================================================================

/// Bodies the specification rules out: each required field missing, each typed
/// field with a value of another type, and a value no union branch accepts.
/// Every one is confirmed invalid by the contract validator before it is used,
/// so coercible types and server-assigned (`readOnly`) fields are not mistaken
/// for violations.
fn negative_payloads(plan: &BodyPlan, body: &JsonValue) -> Vec<(String, JsonValue)> {
    const PER_KIND: usize = 4;
    let Some((ref validator, ref schema)) = plan.contract else {
        return Vec::new();
    };
    let book = &validator.table().schemas;
    let Some(node) = book.effective(schema) else {
        return Vec::new();
    };
    let mut candidates = Vec::new();
    if let Some(obj) = body.as_object() {
        let missing = obj.keys().map(|name| {
            let mut without = obj.clone();
            without.shift_remove(name);
            (
                format!("missing required field `{name}`"),
                JsonValue::Object(without),
            )
        });
        candidates.extend(
            missing
                .filter(|(_, candidate)| plan.is_invalid(candidate))
                .take(PER_KIND),
        );
        let wrong_type = node.properties.iter().filter_map(|prop| {
            let wrong = match book.effective(&prop.schema)?.kind? {
                SchemaKind::String => json!(12345),
                SchemaKind::Integer | SchemaKind::Number => json!("not-a-number"),
                SchemaKind::Boolean => json!("not-a-bool"),
                SchemaKind::Array => json!({ "invalid": true }),
                SchemaKind::Object => json!("not-an-object"),
                SchemaKind::Any => return None,
            };
            if is_read_only(book, &prop.schema) {
                return None;
            }
            let mut candidate = obj.clone();
            candidate.insert(prop.name.to_string(), wrong);
            Some((
                format!("wrong JSON type for field `{}`", prop.name),
                JsonValue::Object(candidate),
            ))
        });
        candidates.extend(
            wrong_type
                .filter(|(_, candidate)| plan.is_invalid(candidate))
                .take(PER_KIND),
        );
    }
    let has_union = !node.one_of.is_empty()
        || node
            .validation
            .as_deref()
            .is_some_and(|v| !v.one_of.is_empty() || !v.any_of.is_empty());
    if has_union {
        candidates.extend(
            [
                json!({ "__ferrimock_union_mismatch__": true }),
                json!(987_654_321_i64),
                json!(false),
            ]
            .into_iter()
            .find(|candidate| plan.is_invalid(candidate))
            .map(|candidate| ("oneOf/anyOf union mismatch".to_string(), candidate)),
        );
    }
    candidates
}

// ============================================================================
// Finding Accumulation & Tier 1 / Tier 2 / Tier 3 Evaluation
// ============================================================================

fn finding(
    code: &str,
    rule: &str,
    subject: impl Into<String>,
    message: impl Into<String>,
) -> CheckFinding {
    let unchecked = code.starts_with('U');
    CheckFinding {
        code: code.to_string(),
        rule: rule.to_string(),
        category: CheckCategory::Differential,
        severity: if unchecked {
            DiagnosticSeverity::Info
        } else {
            DiagnosticSeverity::Error
        },
        verdict: if unchecked {
            FindingVerdict::Unchecked
        } else {
            FindingVerdict::Violated
        },
        subject: subject.into(),
        message: message.into(),
        location: None,
        fix_hint: None,
        counterexample: None,
    }
}

fn trace_step(req: &ConcreteRequest, expected: &str, actual: impl Into<String>) -> TraceStep {
    TraceStep {
        request: req.clone(),
        advance_clock_ms: None,
        expected_note: Some(expected.to_string()),
        actual_note: Some(actual.into()),
    }
}

fn trace_of(summary: impl Into<String>, steps: Vec<TraceStep>, reproduced: bool) -> Counterexample {
    Counterexample {
        summary: summary.into(),
        steps,
        loop_start: None,
        self_verified: reproduced,
        timeline_ascii: None,
        script: None,
    }
}

struct OracleCollector<'a> {
    cfg: &'a DifferentialConfig,
    detector: TypeDetector,
    findings: Vec<CheckFinding>,
    /// Position in `findings` of everything reported so far.
    seen: FxHashMap<(String, String, String), usize>,
    /// Operations at least one of whose responses was evaluated.
    covered: FxHashSet<String>,
    sampled_ok: usize,
    run_contract: bool,
    run_differential: bool,
}

impl<'a> OracleCollector<'a> {
    fn new(cfg: &'a DifferentialConfig, run_contract: bool, run_differential: bool) -> Self {
        Self {
            cfg,
            detector: TypeDetector::new(),
            findings: Vec::new(),
            seen: FxHashMap::default(),
            covered: FxHashSet::default(),
            sampled_ok: 0,
            run_contract,
            run_differential,
        }
    }

    /// Report a finding once. Observing the same violation again is what turns
    /// its counterexample from a recording into a reproduction.
    fn push_unique(&mut self, dedup_detail: &str, finding: CheckFinding) {
        let key = (
            finding.code.clone(),
            finding.subject.clone(),
            dedup_detail.to_string(),
        );
        if let Some(&idx) = self.seen.get(&key) {
            if let Some(cx) = self
                .findings
                .get_mut(idx)
                .and_then(|f| f.counterexample.as_mut())
            {
                cx.self_verified = true;
            }
            return;
        }
        self.seen.insert(key, self.findings.len());
        self.findings.push(finding);
    }

    fn report_response(
        &mut self,
        dedup: &str,
        req: &ConcreteRequest,
        expected: &str,
        actual: &str,
        hint: &str,
        found: CheckFinding,
    ) {
        let summary = format!("{} on {} {}", found.rule, req.method, req.url);
        self.push_unique(
            dedup,
            CheckFinding {
                location: Some(req.full_url(Some(&self.cfg.target_url))),
                fix_hint: Some(hint.to_string()),
                counterexample: (found.severity != DiagnosticSeverity::Info)
                    .then(|| trace_of(summary, vec![trace_step(req, expected, actual)], false)),
                ..found
            },
        );
    }

    /// Evaluate Tier 1 (Availability), Tier 2 (OpenAPI Contract), and Tier 3
    /// (Bidirectional Refinement: Provider Breaking Drift vs Stale Mock Drift)
    /// for one observed exchange. Returns whether anything was wrong with it.
    fn evaluate_exchange(
        &mut self,
        op: &DiscoveredOp,
        req: &ConcreteRequest,
        live: &HttpObservation,
        mock: Option<&HttpObservation>,
        bound: &FxHashSet<String>,
    ) -> bool {
        let subject = op.label();
        self.covered.insert(subject.clone());
        let before = self.sampled_ok;

        // Tier 1: Availability (V070)
        if live.transport_error.is_some() || live.status >= 500 {
            let detail = live.summary();
            let message = if live.transport_error.is_some() {
                format!("live request failed or timed out: {detail}")
            } else {
                format!("live server returned {detail}")
            };
            let key = if live.transport_error.is_some() {
                "transport-error".to_string()
            } else {
                format!("5xx-{}", live.status)
            };
            self.report_response(
                &key,
                req,
                "a response below 500",
                &detail,
                "Verify that the target is up, and investigate the failure on this request.",
                finding("V070", "live-availability", subject, message),
            );
            return true;
        }
        if live.status == 429 {
            self.push_unique(
                "rate-limited",
                finding(
                    "U070",
                    "live-operation-unchecked",
                    subject,
                    "the server kept answering 429 Too Many Requests",
                ),
            );
            return false;
        }
        let mut wrong = false;
        if live.declares_json() && !live.body.is_empty() && live.json.is_none() {
            wrong = true;
            self.report_response(
                "malformed-json",
                req,
                "valid JSON body",
                "malformed JSON",
                "Ensure JSON endpoints always emit valid UTF-8 JSON.",
                finding(
                    "V070",
                    "live-availability",
                    subject.clone(),
                    "live response declared JSON content-type but returned invalid UTF-8/JSON",
                ),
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
                self.sampled_ok += 1;
            }
            for v in violations {
                wrong = true;
                self.report_response(
                    &format!("{}:{}:{}", v.location.as_str(), v.pointer, v.keyword),
                    req,
                    &v.expected,
                    &v.actual,
                    &format!("Expected {}, got {}.", v.expected, v.actual),
                    finding(
                        "V071",
                        "live-openapi-contract",
                        subject.clone(),
                        format!(
                            "live response violated OpenAPI contract at `{}` [{}]: {}",
                            display_ptr(&v.pointer),
                            v.keyword,
                            v.message
                        ),
                    ),
                );
            }
        }

        if self.run_differential
            && let Some(mock) = mock
        {
            wrong |= self.evaluate_refinement(op, req, live, mock, bound);
        } else if !wrong && self.sampled_ok == before && (200..400).contains(&live.status) {
            self.sampled_ok += 1;
        }
        wrong
    }

    /// Tier 3: Provider Breaking Drift (V072) vs Stale Mock Drift (V073, V079).
    fn evaluate_refinement(
        &mut self,
        op: &DiscoveredOp,
        req: &ConcreteRequest,
        live: &HttpObservation,
        mock: &HttpObservation,
        bound: &FxHashSet<String>,
    ) -> bool {
        // A refused write says something about the body that was made up for it,
        // not about the provider.
        let comparable = req.method == "GET" || (200..300).contains(&live.status);
        if comparable && is_breaking_status_change(mock.status, live.status) {
            self.report_response(
                &format!("status-{}-{}", mock.status, live.status),
                req,
                &format!("HTTP {} (mock)", mock.status),
                &format!("HTTP {} (live)", live.status),
                "Check whether the live endpoint regressed or requires updated auth/parameters.",
                finding(
                    "V072",
                    "provider-breaking-drift",
                    op.label(),
                    format!(
                        "provider breaking status drift: mock returned {} but live returned {}",
                        mock.status, live.status
                    ),
                ),
            );
            return true;
        }
        let (Some(mock_json), Some(live_json)) = (&mock.json, &live.json) else {
            return false;
        };
        if !(200..300).contains(&mock.status) || !(200..300).contains(&live.status) {
            return false;
        }
        let mut drifts = Vec::new();
        diff_mock_vs_live_json(
            "",
            "",
            mock_json,
            live_json,
            &op.success_schema(live.status),
            &DiffContext {
                detector: &self.detector,
                bound,
            },
            &mut drifts,
        );
        let structural = drifts.iter().any(|d| d.kind != DriftKind::ValueDrift);
        if !structural {
            self.sampled_ok += 1;
        }
        for drift in drifts {
            let (code, rule, hint) = match drift.kind {
                DriftKind::Breaking => (
                    "V072",
                    "provider-breaking-drift",
                    format!(
                        "Restore field `{}` on the live provider or update the API contract.",
                        drift.pointer
                    ),
                ),
                DriftKind::StaleSchema => (
                    "V073",
                    "stale-mock-drift",
                    format!(
                        "Update mock fixtures/schema to include `{}` returned by the live API.",
                        drift.pointer
                    ),
                ),
                DriftKind::ValueDrift => (
                    "V079",
                    "stale-mock-value-drift",
                    format!(
                        "Verify whether non-volatile constant drift at `{}` indicates stale mock fixture data.",
                        drift.pointer
                    ),
                ),
            };
            let severity = match drift.kind {
                DriftKind::Breaking => DiagnosticSeverity::Error,
                DriftKind::StaleSchema => DiagnosticSeverity::Warning,
                DriftKind::ValueDrift => DiagnosticSeverity::Info,
            };
            self.report_response(
                &format!("{rule}:{}", drift.pointer),
                req,
                &format!("`{}` as in the mock", drift.pointer),
                &drift.detail,
                &hint,
                CheckFinding {
                    severity,
                    ..finding(code, rule, op.label(), drift.detail.clone())
                },
            );
        }
        structural
    }
}

// ============================================================================
// Tier 6: Zero-LLM Segura Metamorphic Relations (V078)
// ============================================================================

fn extract_list_items(body: &JsonValue) -> Option<&[JsonValue]> {
    if let Some(arr) = body.as_array() {
        return Some(arr.as_slice());
    }
    let obj = body.as_object()?;
    ["items", "data", "results", "records", "entries", "nodes"]
        .iter()
        .filter_map(|key| obj.get(*key))
        .chain(obj.values())
        .find_map(JsonValue::as_array)
        .map(Vec::as_slice)
}

/// How one evaluation of a relation came out.
enum Relation {
    Holds,
    Violated { message: String, actual: String },
    NotApplicable(Option<String>),
}

impl OracleCollector<'_> {
    /// Evaluate a relation between live responses. The data behind them may
    /// change at any time, so a violation only counts when it happens again.
    async fn check_relation(
        &mut self,
        session: &LiveSession,
        op: &DiscoveredOp,
        rule: &str,
        hint: &str,
        requests: &[ConcreteRequest],
        judge: impl Fn(&[HttpObservation]) -> Relation,
    ) {
        let mut violated = None;
        for _ in 0..2 {
            let mut seen = Vec::with_capacity(requests.len());
            for req in requests {
                seen.push(session.send(req).await);
            }
            match judge(&seen) {
                Relation::Holds if violated.is_none() => {
                    self.sampled_ok += 1;
                    return;
                }
                Relation::NotApplicable(reason) if violated.is_none() => {
                    if let Some(reason) = reason {
                        self.push_unique(rule, finding("U078", rule, op.label(), reason));
                    }
                    return;
                }
                Relation::Holds | Relation::NotApplicable(_) => {
                    self.push_unique(
                        rule,
                        finding(
                            "U078",
                            rule,
                            op.label(),
                            "a violation was seen once and did not reproduce; the data may have changed in between",
                        ),
                    );
                    return;
                }
                Relation::Violated { message, actual } => violated = Some((message, actual)),
            }
        }
        let Some((message, actual)) = violated else {
            return;
        };
        let steps = requests
            .iter()
            .map(|req| trace_step(req, "the relation to hold", actual.clone()))
            .collect();
        let dedup = message.clone();
        self.push_unique(
            &dedup,
            CheckFinding {
                location: requests
                    .last()
                    .map(|req| req.full_url(Some(&self.cfg.target_url))),
                fix_hint: Some(hint.to_string()),
                counterexample: Some(trace_of(message.clone(), steps, true)),
                ..finding("V078", rule, op.label(), message)
            },
        );
    }
}

fn successful_items(obs: &HttpObservation) -> Option<&[JsonValue]> {
    (obs.reply() == Reply::Applied)
        .then(|| obs.json.as_ref().and_then(extract_list_items))
        .flatten()
}

async fn run_metamorphic_relations(
    session: &LiveSession,
    op: &DiscoveredOp,
    group: Option<&CrudResourceGroup>,
    baseline_req: &ConcreteRequest,
    baseline: &HttpObservation,
    collector: &mut OracleCollector<'_>,
) {
    let Some(ref baseline_json) = baseline.json else {
        return;
    };
    let schema = op.success_schema(baseline.status);
    let detector = TypeDetector::new();
    let unbound = FxHashSet::default();
    collector
        .check_relation(
            session,
            op,
            "metamorphic-read-idempotence",
            "Ensure GET endpoints are side-effect free and return stable shapes.",
            &[baseline_req.clone(), baseline_req.clone()],
            |seen| {
                let [first, second] = seen else {
                    return Relation::NotApplicable(None);
                };
                if [first, second].iter().any(|obs| {
                    matches!(
                        obs.reply(),
                        Reply::Refused | Reply::Unknown | Reply::NotSent
                    )
                }) {
                    return Relation::NotApplicable(None);
                }
                let mut drifts = Vec::new();
                if let (Some(a), Some(b)) = (&first.json, &second.json) {
                    let ctx = DiffContext {
                        detector: &detector,
                        bound: &unbound,
                    };
                    diff_mock_vs_live_json("", "", a, b, &schema, &ctx, &mut drifts);
                }
                let shape_changed = drifts.iter().any(|d| d.kind == DriftKind::Breaking);
                if first.status == second.status && !shape_changed {
                    return Relation::Holds;
                }
                Relation::Violated {
                    message: format!(
                        "MR-Read-Idempotence violated: consecutive GETs returned {} vs {}",
                        first.status, second.status
                    ),
                    actual: format!("HTTP {} then HTTP {}", first.status, second.status),
                }
            },
        )
        .await;

    let Some(baseline_items) = extract_list_items(baseline_json) else {
        return;
    };
    let id_of = |item: &JsonValue| {
        group.map_or_else(
            || identifier_in(item.as_object()?, "", "id"),
            |group| group.id_of(item),
        )
    };

    // Only a declared parameter is sent: an endpoint that never promised to
    // paginate is free to ignore or reject `?limit=2`.
    let limit = op
        .query_params()
        .find(|p| {
            matches!(
                p.name.as_str(),
                "limit" | "per_page" | "page_size" | "pageSize" | "first" | "count" | "take"
            )
        })
        .and_then(|p| Some((p.name.as_str(), smallest_page(op, p)?)));

    if let Some((name, size)) = limit {
        let size_text = size.to_string();
        let mut limited = baseline_req.clone();
        limited.url = append_query_param(&baseline_req.url, name, &size_text);
        collector
            .check_relation(
                session,
                op,
                "metamorphic-limit",
                &format!("Enforce upper bound `{name}` on list query results."),
                std::slice::from_ref(&limited),
                |seen| match seen.first().and_then(successful_items) {
                    None => Relation::NotApplicable(None),
                    Some(items) if items.len() <= size => Relation::Holds,
                    Some(items) => Relation::Violated {
                        message: format!(
                            "MR-Limit violated: requested `{name}={size}` but live server returned {} items",
                            items.len()
                        ),
                        actual: format!("{} items returned", items.len()),
                    },
                },
            )
            .await;

        let page = op
            .query_params()
            .map(|p| p.name.as_str())
            .find(|p| matches!(*p, "offset" | "page"));
        if let Some(page) = page
            && baseline_items.len() > size
        {
            let positions = if page == "offset" {
                ["0", size_text.as_str()]
            } else {
                ["1", "2"]
            };
            let pages = positions.map(|value| ConcreteRequest {
                url: append_query_param(&limited.url, page, value),
                ..baseline_req.clone()
            });
            collector
                .check_relation(
                    session,
                    op,
                    "metamorphic-pagination-partition",
                    "Ensure pagination pages are strictly disjoint with deterministic ordering.",
                    &pages,
                    |seen| {
                        let mut pages = seen.iter().map(successful_items);
                        let (Some(Some(one)), Some(Some(two))) = (pages.next(), pages.next())
                        else {
                            return Relation::NotApplicable(Some(
                                "a page request was not answered with a list".to_string(),
                            ));
                        };
                        let ids = |items: &[JsonValue]| -> BTreeSet<String> {
                            items.iter().filter_map(id_of).collect()
                        };
                        let (one_ids, two_ids) = (ids(one), ids(two));
                        if one_ids.is_empty() || two_ids.is_empty() {
                            return Relation::NotApplicable(Some(
                                "paginated items have no identifiable ID key, or a page was empty"
                                    .to_string(),
                            ));
                        }
                        let shared: Vec<&String> = one_ids.intersection(&two_ids).collect();
                        if shared.is_empty() {
                            return Relation::Holds;
                        }
                        Relation::Violated {
                            message: format!(
                                "MR-Pagination-Partition violated: page 1 and page 2 share {} duplicate item IDs ({shared:?})",
                                shared.len()
                            ),
                            actual: format!("overlap: {shared:?}"),
                        }
                    },
                )
                .await;
        }
    }

    // MR-Filter-Soundness: filtering by a declared parameter that is also a
    // field must not return items that hold another value in it.
    for param in op.query_params().map(|p| p.name.as_str()) {
        let sample = baseline_items
            .iter()
            .filter_map(|item| item.as_object()?.get(param))
            .find_map(|v| Some((query_text(v)?, v.is_string())));
        let Some((wanted, is_text)) = sample else {
            continue;
        };
        let mut filtered = baseline_req.clone();
        filtered.url = append_query_param(&baseline_req.url, param, &wanted);
        // Text filters are commonly case-insensitive or partial matches.
        let matches = |value: &JsonValue| {
            query_text(value).is_none_or(|text| {
                text == wanted || (is_text && text.to_lowercase().contains(&wanted.to_lowercase()))
            })
        };
        collector
            .check_relation(
                session,
                op,
                "metamorphic-filter-soundness",
                &format!("Apply filter predicate `{param}` accurately on list results."),
                std::slice::from_ref(&filtered),
                |seen| {
                    let Some(items) = seen.first().and_then(successful_items) else {
                        return Relation::NotApplicable(None);
                    };
                    let strays = items
                        .iter()
                        .filter_map(|item| item.as_object()?.get(param))
                        .filter(|value| !matches(value))
                        .count();
                    if strays == 0 {
                        return Relation::Holds;
                    }
                    Relation::Violated {
                        message: format!(
                            "MR-Filter-Soundness violated for `{param}={wanted}`: {strays} of {} returned items do not match",
                            items.len()
                        ),
                        actual: format!("{strays} items with another `{param}`"),
                    }
                },
            )
            .await;
    }
}

/// The smallest page size from 2 up that the specification allows.
fn smallest_page(op: &DiscoveredOp, param: &Parameter) -> Option<usize> {
    let allowed = |size: usize| {
        let (Some(validator), Some(schema)) = (&op.validator, &param.schema) else {
            return true;
        };
        validator
            .validate_value(schema, &json!(size), ValidationDirection::Request)
            .is_empty()
    };
    [2usize, 5, 10, 20, 25, 50, 100]
        .into_iter()
        .find(|size| allowed(*size))
}

fn append_query_param(url: &str, key: &str, val: &str) -> String {
    let sep = if url.contains('?') { '&' } else { '?' };
    format!(
        "{url}{sep}{}={}",
        urlencoding::encode(key),
        urlencoding::encode(val)
    )
}

/// A conditional request with the current `ETag` has to be answered `304`. A
/// `200` with another tag only says that the resource changed in between.
async fn check_etag_conditional_get(
    session: &LiveSession,
    op: &DiscoveredOp,
    req: &ConcreteRequest,
    obs: &HttpObservation,
    collector: &mut OracleCollector<'_>,
) {
    let Some(mut etag) = obs.etag().map(str::to_string) else {
        return;
    };
    let mut ignored = false;
    for _ in 0..3 {
        let mut conditional = req.clone();
        conditional
            .headers
            .push(("if-none-match".to_string(), etag.clone()));
        let answer = session.send(&conditional).await;
        if answer.reply() == Reply::NotModified {
            if !ignored {
                collector.sampled_ok += 1;
            }
            return;
        }
        if answer.reply() != Reply::Applied {
            return;
        }
        if let Some(current) = answer.etag().filter(|current| *current != etag) {
            etag = current.to_string();
            continue;
        }
        collector.report_response(
            "etag-if-none-match",
            &conditional,
            "HTTP 304",
            &format!("HTTP {}", answer.status),
            "Honor `If-None-Match` by returning `304 Not Modified` when the resource ETag matches.",
            finding(
                "V074",
                "protocol-etag-not-modified",
                op.label(),
                format!(
                    "server returned ETag `{etag}` but ignored `If-None-Match: {etag}` (returned {} instead of 304)",
                    answer.status
                ),
            ),
        );
        if ignored {
            return;
        }
        ignored = true;
    }
}

// ============================================================================
// Tier 4 & Tier 5: Protocol Semantics, Stateful Lifecycle, Negative Data, BOLA
// ============================================================================

/// One step of a sequence as it was executed on both sides.
struct Exchange {
    step: SymbolicStep,
    request: ConcreteRequest,
    live: HttpObservation,
    mock: Option<HttpObservation>,
}

impl Exchange {
    fn is(&self, method: &str) -> bool {
        self.step.method.eq_ignore_ascii_case(method)
    }

    fn reads_item(&self) -> bool {
        self.is("GET") && !self.step.consumes.is_empty()
    }
}

/// What a read after each kind of write has to show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LifecycleLaw {
    Create,
    Update,
    Delete,
}

impl LifecycleLaw {
    const ALL: [Self; 3] = [Self::Create, Self::Update, Self::Delete];

    const fn rule(self) -> &'static str {
        match self {
            Self::Create => "resource-availability",
            Self::Update => "lost-update",
            Self::Delete => "use-after-free",
        }
    }

    const fn claim(self) -> &'static str {
        match self {
            Self::Create => {
                "ResourceAvailability violated: newly created resource was not readable with HTTP 200"
            }
            Self::Update => {
                "an update was acknowledged with 2xx, but a later GET still returned the previous values"
            }
            Self::Delete => {
                "UseAfterFree violated: GET after DELETE returned 2xx instead of 404/410"
            }
        }
    }

    const fn hint(self) -> &'static str {
        match self {
            Self::Create => "Ensure POST-created resources are immediately readable via GET.",
            Self::Update => "Persist acknowledged updates before answering 2xx.",
            Self::Delete => {
                "Ensure DELETE removes or tombstones the resource so subsequent GETs return 404 or 410."
            }
        }
    }

    /// `Some(true)` when the trace breaks the law, `None` when it never put it
    /// to the test.
    fn judge(self, trace: &[Exchange], fields: &[String]) -> Option<bool> {
        let mut created = false;
        let mut deleted = false;
        let mut last_seen: Option<&JsonMap<String, JsonValue>> = None;
        let mut sent: Option<&JsonMap<String, JsonValue>> = None;
        let mut upheld = None;
        for exchange in trace {
            let reply = exchange.live.reply();
            if exchange.is("POST") {
                created = reply == Reply::Applied;
                last_seen = exchange.live.record();
            } else if exchange.is("DELETE") {
                deleted = created && reply == Reply::Applied;
                sent = None;
            } else if exchange.reads_item() {
                let broken = match self {
                    Self::Create if created && !deleted => match reply {
                        Reply::Applied => Some(false),
                        Reply::Missing | Reply::Denied | Reply::Other => Some(true),
                        _ => None,
                    },
                    Self::Delete if deleted => match reply {
                        Reply::Applied => Some(true),
                        Reply::Missing => Some(false),
                        _ => None,
                    },
                    Self::Update if reply == Reply::Applied => {
                        sent.zip(last_seen).zip(exchange.live.record()).and_then(
                            |((sent, before), after)| is_update_lost(fields, sent, before, after),
                        )
                    }
                    _ => None,
                };
                if broken == Some(true) {
                    return broken;
                }
                upheld = upheld.or(broken);
                if reply == Reply::Applied {
                    last_seen = exchange.live.record();
                    sent = None;
                }
            } else if reply == Reply::Applied && !exchange.step.consumes.is_empty() {
                sent = exchange.step.body.as_ref().and_then(JsonValue::as_object);
            }
        }
        upheld
    }
}

/// Whether none of the updated fields shows any trace of the update. A field
/// the server rewrote, or one it does not return, proves nothing.
fn is_update_lost(
    fields: &[String],
    sent: &JsonMap<String, JsonValue>,
    before: &JsonMap<String, JsonValue>,
    after: &JsonMap<String, JsonValue>,
) -> Option<bool> {
    let mut changed: Vec<bool> = Vec::new();
    for name in fields {
        if let (Some(new), Some(old), Some(now)) =
            (sent.get(name), before.get(name), after.get(name))
            && new != old
        {
            changed.push(now != old);
        }
    }
    (!changed.is_empty()).then(|| changed.iter().all(|c| !c))
}

/// Run a sequence and remove everything it created, whatever happened.
async fn run_sequence(
    session: &LiveSession,
    group: &CrudResourceGroup,
    steps: &[SymbolicStep],
    parents: &PathEnv,
    unique: &[(String, JsonValue)],
    matcher: Option<&MockMatcher>,
) -> Vec<Exchange> {
    let mark = session.mark();
    let id_var = &group.id_param_name;
    let mut env_live = parents.clone();
    let mut env_mock = parents.clone();
    let mut trace = Vec::with_capacity(steps.len());

    for step in steps {
        let request = build_concrete_request(step, &env_live, session.auth.as_deref());
        let mock = match matcher {
            Some(matcher) => {
                let request = build_concrete_request(step, &env_mock, session.auth.as_deref());
                execute_mock_request(matcher, &request).await
            }
            None => None,
        };
        let creates = step.method.eq_ignore_ascii_case("POST");
        let mut stuck = false;
        let live = if creates {
            let made = session.create(group, request.clone(), unique, true).await;
            if let Some((id, _)) = made.owned {
                env_live.insert(id_var.clone(), id);
            } else {
                stuck = true;
            }
            if let Some(id) = mock
                .as_ref()
                .and_then(|m| group.created_id(m, &group.collection_path))
            {
                env_mock.insert(id_var.clone(), id);
            }
            made.observation
        } else {
            session.send(&request).await
        };
        if step.method.eq_ignore_ascii_case("DELETE") && live.reply() == Reply::Applied {
            session.release(request.path_and_query().0);
        }
        trace.push(Exchange {
            step: step.clone(),
            request,
            live,
            mock,
        });
        if stuck {
            break;
        }
    }
    session.clean_up(mark).await;
    trace
}

struct SandboxRun<'a> {
    session: &'a LiveSession,
    matcher: &'a MockMatcher,
    group: &'a CrudResourceGroup,
    create_op: &'a DiscoveredOp,
    parents: PathEnv,
    create_plan: Option<BodyPlan>,
    update_plan: Option<BodyPlan>,
    /// Fields an update changes.
    updated_fields: Vec<String>,
    subject: String,
}

/// Exercise one collection. The first visit runs every check; later ones only
/// repeat the lifecycle with new values.
async fn run_sandbox_resource_checks(
    session: &LiveSession,
    matcher: &MockMatcher,
    groups: &[CrudResourceGroup],
    group: &CrudResourceGroup,
    known: &KnownIds,
    max_states: usize,
    first_visit: bool,
    collector: &mut OracleCollector<'_>,
) {
    let Some(ref create_op) = group.create_op else {
        return;
    };
    let mark = session.mark();
    let subject = group.collection_path.clone();
    let prepared = async {
        if !group.has_item_operation() {
            return Err(
                "the API declares no operation on a single item, so nothing created here could be tracked or removed"
                    .to_string(),
            );
        }
        let create_plan = BodyPlan::for_op(create_op, max_states)?;
        let parents = live_parents(session, groups, group, known, max_states).await?;
        Ok((create_plan, parents))
    }
    .await;
    let (create_plan, parents) = match prepared {
        Ok(prepared) => prepared,
        Err(reason) => {
            session.clean_up(mark).await;
            collector.push_unique("sandbox", unchecked_resource(&subject, &reason));
            return;
        }
    };
    let update_plan = group.update_op.as_ref().and_then(|op| {
        BodyPlan::for_op(op, max_states).unwrap_or_else(|reason| {
            collector.push_unique("update", unchecked_resource(&subject, &reason));
            None
        })
    });
    let mut run = SandboxRun {
        session,
        matcher,
        group,
        create_op,
        parents,
        create_plan,
        updated_fields: update_plan
            .iter()
            .flat_map(|p| p.fields.iter().map(|(name, _)| name.clone()))
            .collect(),
        update_plan,
        subject,
    };
    let created = run.check_lifecycle(collector).await;
    if first_visit {
        if created {
            run.check_stale_if_match(collector).await;
            run.check_idempotency_replay(collector).await;
            run.check_authorization(collector).await;
        }
        run.check_negative_data(collector).await;
    }
    session.clean_up(mark).await;
}

fn unchecked_resource(subject: &str, reason: &str) -> CheckFinding {
    finding(
        "U075",
        "sandbox-resource-unchecked",
        subject,
        format!("not every sandbox check could run on `{subject}`: {reason}"),
    )
}

impl SandboxRun<'_> {
    fn lifecycle_steps(&self) -> (Vec<SymbolicStep>, Vec<(String, JsonValue)>) {
        let group = self.group;
        let consumes = |mut step: SymbolicStep| {
            step.consumes = vec![group.id_param_name.clone()];
            step
        };
        let mut steps = Vec::new();
        steps.extend(group.list_op.as_ref().map(|op| op.step(0)));
        let mut create = self.create_op.step(1);
        create.produces = vec![group.id_param_name.clone()];
        let mut unique = Vec::new();
        if let Some(ref plan) = self.create_plan {
            let (body, varied) = plan.body(self.session.nonce());
            unique = plan.unique_values(&varied);
            create.body = Some(body);
        }
        steps.push(create);
        let read = |id| group.get_op.as_ref().map(|op| consumes(op.step(id)));
        steps.extend(read(2));
        if let Some(ref op) = group.update_op {
            let body = self
                .update_plan
                .as_ref()
                .map(|plan| plan.body(self.session.nonce()).0);
            if body.is_some() {
                let mut update = consumes(op.step(3));
                update.body = body;
                steps.push(update);
                steps.extend(read(4));
            }
        }
        if let Some(ref op) = group.delete_op {
            steps.push(consumes(op.step(5)));
            steps.extend(read(6));
        }
        (steps, unique)
    }

    /// Drop the steps other checks repeat, then the update, before losing the
    /// create/delete core to `max_depth`.
    fn fit_to_depth(&self, steps: &mut Vec<SymbolicStep>, collector: &mut OracleCollector<'_>) {
        let limit = collector.cfg.max_depth;
        if limit == 0 || steps.len() <= limit {
            return;
        }
        for expendable in [&[0usize][..], &[3, 4]] {
            if steps.len() > limit {
                steps.retain(|s| !expendable.contains(&s.id));
            }
        }
        steps.truncate(limit);
        collector.push_unique(
            "max-depth",
            unchecked_resource(
                &self.subject,
                &format!("max_depth={limit} leaves room for only part of the lifecycle"),
            ),
        );
    }

    /// Lockstep create, read, update, delete. Returns whether the server
    /// created anything.
    async fn check_lifecycle(&mut self, collector: &mut OracleCollector<'_>) -> bool {
        let (steps, unique, trace) = loop {
            let (mut steps, unique) = self.lifecycle_steps();
            self.fit_to_depth(&mut steps, collector);
            let trace = run_sequence(
                self.session,
                self.group,
                &steps,
                &self.parents,
                &unique,
                Some(self.matcher),
            )
            .await;
            let refused_body = trace
                .iter()
                .any(|x| x.is("POST") && x.live.reply() == Reply::Rejected);
            if refused_body
                && let Some(plan) = self.create_plan.as_mut().filter(|plan| plan.varies())
            {
                plan.fix_fields();
                continue;
            }
            break (steps, unique, trace);
        };

        let mut deleted = false;
        for exchange in &trace {
            let mut bound: FxHashSet<String> = self.parents.values().cloned().collect();
            for obs in [Some(&exchange.live), exchange.mock.as_ref()]
                .into_iter()
                .flatten()
            {
                bound.extend(obs.json.as_ref().and_then(|json| self.group.id_of(json)));
            }
            for sent in trace.iter().filter_map(|x| x.step.body.as_ref()) {
                bound.extend(
                    sent.as_object()
                        .into_iter()
                        .flat_map(JsonMap::values)
                        .filter_map(scalar_text),
                );
            }
            let op = match exchange.step.id {
                0 => self.group.list_op.as_ref(),
                1 => Some(self.create_op),
                3 => self.group.update_op.as_ref(),
                5 => self.group.delete_op.as_ref(),
                _ => self.group.get_op.as_ref(),
            };
            if let Some(op) = op.filter(|_| !deleted) {
                collector.evaluate_exchange(
                    op,
                    &exchange.request,
                    &exchange.live,
                    exchange.mock.as_ref(),
                    &bound,
                );
            }
            deleted |= exchange.is("DELETE") && exchange.live.reply() == Reply::Applied;
        }

        for law in LifecycleLaw::ALL {
            match law.judge(&trace, &self.updated_fields) {
                Some(false) => collector.sampled_ok += 1,
                Some(true) => {
                    self.report_lifecycle(law, &steps, &unique, &trace, collector)
                        .await;
                }
                None => {}
            }
        }

        for exchange in &trace {
            let needed = !matches!(
                exchange.live.reply(),
                Reply::Applied | Reply::Accepted | Reply::Missing
            );
            if exchange.is("POST") && !trace.iter().any(|x| !x.step.consumes.is_empty()) {
                let made = Creation {
                    request: exchange.request.clone(),
                    observation: exchange.live.clone(),
                    owned: None,
                    unique: Vec::new(),
                };
                collector.push_unique(
                    "sandbox",
                    unchecked_resource(&self.subject, &made.problem()),
                );
                return false;
            }
            if needed && !exchange.is("POST") && !exchange.is("GET") {
                collector.push_unique(
                    &format!("step-{}", exchange.step.id),
                    unchecked_resource(
                        &self.subject,
                        &format!(
                            "{} was answered with {}",
                            exchange.step.method,
                            exchange.live.summary()
                        ),
                    ),
                );
            }
        }
        true
    }

    async fn report_lifecycle(
        &self,
        law: LifecycleLaw,
        steps: &[SymbolicStep],
        unique: &[(String, JsonValue)],
        trace: &[Exchange],
        collector: &mut OracleCollector<'_>,
    ) {
        let shrunk = if collector.cfg.shrink {
            shrink_sequence_async(steps, |candidate| {
                let session = self.session.clone();
                let group = self.group.clone();
                let parents = self.parents.clone();
                let unique = unique.to_vec();
                let fields = self.updated_fields.clone();
                async move {
                    let trace =
                        run_sequence(&session, &group, &candidate, &parents, &unique, None).await;
                    law.judge(&trace, &fields) == Some(true)
                }
            })
            .await
        } else {
            steps.to_vec()
        };
        let replay = run_sequence(
            self.session,
            self.group,
            &shrunk,
            &self.parents,
            unique,
            None,
        )
        .await;
        let reproduced = law.judge(&replay, &self.updated_fields) == Some(true);
        // A recording of the violation is worth more than a replay without it.
        let shown = if reproduced { &replay } else { trace };
        let cx_steps: Vec<TraceStep> = shown
            .iter()
            .map(|x| trace_step(&x.request, expectation(law, x), x.live.summary()))
            .collect();
        collector.push_unique(
            law.rule(),
            CheckFinding {
                location: Some(format!(
                    "{}{}",
                    self.session.base_url, self.group.collection_path
                )),
                fix_hint: Some(law.hint().to_string()),
                counterexample: Some(trace_of(
                    format!("{} on {}", law.rule(), self.subject),
                    cx_steps,
                    reproduced,
                )),
                ..finding(
                    "V075",
                    law.rule(),
                    self.subject.clone(),
                    if reproduced {
                        law.claim().to_string()
                    } else {
                        format!("{} (seen once; it did not happen again)", law.claim())
                    },
                )
            },
        );
    }

    async fn create(&mut self) -> Option<(PathEnv, String)> {
        let made = create_resource(
            self.session,
            self.group,
            &self.parents,
            self.create_plan.as_mut(),
            None,
        )
        .await;
        let (id, path) = made.owned?;
        let mut env = self.parents.clone();
        env.insert(self.group.id_param_name.clone(), id);
        Some((env, path))
    }

    /// Stale `If-Match` has to be refused with `412`, once the API has shown
    /// that it hands out entity tags for this resource.
    async fn check_stale_if_match(&mut self, collector: &mut OracleCollector<'_>) {
        let (Some(get_op), Some(update_op)) = (&self.group.get_op, &self.group.update_op) else {
            return;
        };
        let Some(plan) = self.update_plan.clone() else {
            return;
        };
        let Some((env, path)) = self.create().await else {
            return;
        };
        let current = self
            .session
            .send(&self.session.request(get_op, &env, None))
            .await;
        if current.etag().is_none() {
            return;
        }
        for _ in 0..2 {
            let (body, _) = plan.body(self.session.nonce());
            let mut stale = self.session.request(update_op, &env, Some(&body));
            stale.headers.push((
                "if-match".to_string(),
                "\"stale-ferrimock-etag-000\"".to_string(),
            ));
            let obs = self.session.send(&stale).await;
            match obs.reply() {
                Reply::PreconditionFailed => {
                    collector.sampled_ok += 1;
                    return;
                }
                Reply::Applied => collector.report_response(
                    "stale-if-match",
                    &stale,
                    "HTTP 412",
                    &obs.summary(),
                    "Validate `If-Match` against the current ETag and reject mismatches with 412 Precondition Failed.",
                    finding(
                        "V074",
                        "protocol-stale-if-match",
                        update_op.label(),
                        format!(
                            "endpoint `{path}` exposes ETag but accepted stale `If-Match` with HTTP {} instead of 412",
                            obs.status
                        ),
                    ),
                ),
                _ => return,
            }
        }
    }

    /// Replay semantics, for operations that declare an idempotency header.
    async fn check_idempotency_replay(&mut self, collector: &mut OracleCollector<'_>) {
        let Some(header) = self.create_op.idempotency_header().map(str::to_string) else {
            return;
        };
        for _ in 0..2 {
            let key = format!("ferrimock-diff-idem-{}", self.session.nonce().text());
            let first = create_resource(
                self.session,
                self.group,
                &self.parents,
                self.create_plan.as_mut(),
                Some((&header, &key)),
            )
            .await;
            let Some((first_id, _)) = first.owned else {
                return;
            };
            let replay = self
                .session
                .create(self.group, first.request.clone(), &first.unique, true)
                .await;
            if replay.observation.reply() != Reply::Applied {
                return;
            }
            let collection = first.request.path_and_query().0;
            let Some(replayed_id) = self.group.created_id(&replay.observation, collection) else {
                return;
            };
            if replayed_id != first_id {
                collector.report_response(
                    "idempotency-replay",
                    &first.request,
                    &format!("the original resource `{first_id}`"),
                    &format!("another resource `{replayed_id}`"),
                    "Store the response per idempotency key and return it for a replay.",
                    finding(
                        "V074",
                        "protocol-idempotency-replay",
                        self.create_op.label(),
                        format!(
                            "replaying a request with the same `{header}` created a second resource"
                        ),
                    ),
                );
                continue;
            }
            collector.sampled_ok += 1;

            let Some(plan) = self.create_plan.as_ref().filter(|plan| plan.varies()) else {
                return;
            };
            let (other, varied) = plan.body(self.session.nonce());
            let mut conflicting = first.request.clone();
            conflicting.body = Some(other.to_string());
            let answer = self
                .session
                .create(
                    self.group,
                    conflicting.clone(),
                    &plan.unique_values(&varied),
                    true,
                )
                .await;
            match answer.observation.reply() {
                Reply::Refused | Reply::Rejected => {
                    collector.sampled_ok += 1;
                    return;
                }
                Reply::Applied => collector.report_response(
                    "idempotency-payload-mismatch",
                    &conflicting,
                    "HTTP 409 or 422",
                    &answer.observation.summary(),
                    "Hash request payload per idempotency key and return 409/422 on payload mismatch.",
                    finding(
                        "V074",
                        "protocol-idempotency-mismatch",
                        self.create_op.label(),
                        format!(
                            "server reused `{header}` with a DIFFERENT payload and returned HTTP {} instead of 409/422",
                            answer.observation.status
                        ),
                    ),
                ),
                _ => return,
            }
        }
    }

    /// Bodies the specification rules out have to be refused (ST201 / V076).
    async fn check_negative_data(&self, collector: &mut OracleCollector<'_>) {
        let Some(ref plan) = self.create_plan else {
            return;
        };
        let (valid, varied) = plan.body(self.session.nonce());
        let unique = plan.unique_values(&varied);
        for (reason, payload) in negative_payloads(plan, &valid) {
            let mark = self.session.mark();
            let still_there: Vec<_> = unique
                .iter()
                .filter(|(name, value)| payload.get(name) == Some(value))
                .cloned()
                .collect();
            let mut step = self.create_op.step(0);
            step.body = Some(payload);
            let request =
                build_concrete_request(&step, &self.parents, self.session.auth.as_deref());
            let made = self
                .session
                .create(self.group, request.clone(), &still_there, true)
                .await;
            self.session.clean_up(mark).await;
            let obs = &made.observation;
            let crashed = obs.transport_error.is_none() && obs.status >= 500;
            match obs.reply() {
                Reply::Rejected => collector.sampled_ok += 1,
                Reply::Applied | Reply::Accepted => {
                    // Shrinking repeats the creation many times, which is only
                    // fair when every copy can be recognized and removed.
                    let step = if collector.cfg.shrink
                        && obs.status == 201
                        && self.group.delete_op.is_some()
                    {
                        self.shrink_negative(plan, &step).await
                    } else {
                        step
                    };
                    let request =
                        build_concrete_request(&step, &self.parents, self.session.auth.as_deref());
                    let reproduced = obs.status == 201 && self.accepts(&step).await;
                    collector.push_unique(
                        &format!("negative:{reason}"),
                        CheckFinding {
                            location: Some(request.full_url(Some(&self.session.base_url))),
                            fix_hint: Some("Validate request payloads against the OpenAPI schema and return 400/422 on invalid input.".to_string()),
                            counterexample: Some(trace_of(
                                format!("invalid payload ({reason}) accepted with HTTP {}", obs.status),
                                vec![trace_step(&request, "HTTP 400 or 422", obs.summary())],
                                reproduced,
                            )),
                            ..finding(
                                "V076",
                                "negative-data-rejection",
                                self.create_op.label(),
                                format!(
                                    "NegativeDataRejection (ST201) violated: invalid payload ({reason}) was accepted with HTTP {} instead of 4xx",
                                    obs.status
                                ),
                            )
                        },
                    );
                }
                Reply::Unknown | Reply::Refused if crashed => collector.report_response(
                    &format!("negative-5xx:{reason}"),
                    &request,
                    "HTTP 400 or 422",
                    &obs.summary(),
                    "Handle malformed/invalid input cleanly with HTTP 400/422 instead of 5xx.",
                    finding(
                        "V076",
                        "negative-data-rejection",
                        self.create_op.label(),
                        format!(
                            "NegativeDataRejection (ST201) violated: invalid payload ({reason}) crashed server with HTTP {}",
                            obs.status
                        ),
                    ),
                ),
                _ => {}
            }
        }
    }

    async fn accepts(&self, step: &SymbolicStep) -> bool {
        accepts_creation(self.session, self.group, &self.parents, step).await
    }

    async fn shrink_negative(&self, plan: &BodyPlan, step: &SymbolicStep) -> SymbolicStep {
        shrink_step_async(step, |candidate| {
            let session = self.session.clone();
            let group = self.group.clone();
            let parents = self.parents.clone();
            let still_invalid = candidate
                .body
                .as_ref()
                .is_some_and(|body| plan.is_invalid(body));
            async move {
                still_invalid && accepts_creation(&session, &group, &parents, &candidate).await
            }
        })
        .await
    }

    /// Object-level authorization (V077): what tenant A created must be out of
    /// reach for tenant B and for anonymous callers. Tenant A reading it first
    /// is the control that tells a refusal from a broken route.
    async fn check_authorization(&mut self, collector: &mut OracleCollector<'_>) {
        let (Some(_), Some(tenant_b)) = (&collector.cfg.auth_a, collector.cfg.auth_b.clone())
        else {
            return;
        };
        let unchecked = |reason: &str| {
            finding(
                "U077",
                "object-authorization-unchecked",
                self.subject.clone(),
                format!("object-level authorization was not checked: {reason}"),
            )
        };
        let Some(get_op) = self.group.get_op.clone() else {
            let found = unchecked("the API declares no GET for a single item to observe it with");
            collector.push_unique("no-item-get", found);
            return;
        };
        let intruders = [
            ("tenant B", Some(tenant_b), "cross-tenant-bola"),
            ("unauthenticated", None, "ignored-auth"),
        ];
        let group = self.group;
        for (who, credential, rule) in intruders {
            for op in [
                Some(&get_op),
                group.update_op.as_ref(),
                group.delete_op.as_ref(),
            ]
            .into_iter()
            .flatten()
            {
                if op.is_public() {
                    continue;
                }
                let intruder = Intruder {
                    who,
                    credential: credential.as_deref(),
                    rule,
                };
                self.probe_authorization(&get_op, op, &intruder, collector)
                    .await;
            }
        }
    }

    async fn probe_authorization(
        &mut self,
        get_op: &DiscoveredOp,
        op: &DiscoveredOp,
        intruder: &Intruder<'_>,
        collector: &mut OracleCollector<'_>,
    ) {
        let label = op.label();
        let who = intruder.who;
        let unchecked = |reason: String| {
            finding(
                "U077",
                "object-authorization-unchecked",
                label.clone(),
                format!("access by {who} was not checked: {reason}"),
            )
        };
        let mark = self.session.mark();
        for _ in 0..2 {
            let Some((env, path)) = self.create().await else {
                collector.push_unique(who, unchecked("nothing could be created".to_string()));
                return;
            };
            let owner_read = self.session.request(get_op, &env, None);
            let before = self.session.send(&owner_read).await;
            if before.reply() != Reply::Applied {
                collector.push_unique(
                    who,
                    unchecked(format!(
                        "tenant A cannot read it either ({})",
                        before.summary()
                    )),
                );
                return;
            }
            let (body, varied) = self
                .update_plan
                .as_ref()
                .filter(|_| op.method == Method::PUT || op.method == Method::PATCH)
                .map(|plan| plan.body(self.session.nonce()))
                .unzip();
            let mut attempt = self.session.request(op, &env, body.as_ref());
            attempt
                .headers
                .retain(|(name, _)| !name.eq_ignore_ascii_case("authorization"));
            if let Some(token) = intruder.credential {
                attempt
                    .headers
                    .push(("authorization".to_string(), token.to_string()));
            }
            let answer = self.session.send(&attempt).await;
            let succeeded =
                match answer.reply() {
                    Reply::Denied | Reply::Missing => {
                        if intruder.credential.is_some() && answer.status == 401 {
                            collector.push_unique(
                                who,
                                unchecked("its credential was rejected with 401".to_string()),
                            );
                        } else {
                            collector.sampled_ok += 1;
                        }
                        return;
                    }
                    Reply::Applied | Reply::Accepted if op.method == Method::GET => true,
                    Reply::Applied | Reply::Accepted => {
                        // `204` for a resource the caller cannot see, or an upsert
                        // into the caller's own namespace, harms nobody: only what
                        // the owner sees afterwards counts.
                        let after = self.session.send(&owner_read).await;
                        if op.method == Method::DELETE {
                            let gone = after.reply() == Reply::Missing;
                            if gone {
                                self.session.release(&path);
                            }
                            gone
                        } else {
                            let shows_it = after.record().zip(varied.as_ref()).is_some_and(
                                |(record, varied)| {
                                    varied.iter().any(|(name, value)| {
                                        record.get(name) == Some(value)
                                            && before.record().and_then(|r| r.get(name))
                                                != Some(value)
                                    })
                                },
                            );
                            if !shows_it {
                                self.session.adopt(&path, intruder.credential);
                            }
                            shows_it
                        }
                    }
                    _ => {
                        collector.push_unique(
                            who,
                            unchecked(format!(
                                "the attempt was answered with {}",
                                answer.summary()
                            )),
                        );
                        return;
                    }
                };
            if !succeeded {
                collector.sampled_ok += 1;
                break;
            }
            let action = match op.method {
                Method::GET => "readable",
                Method::DELETE => "deletable",
                _ => "writable",
            };
            collector.push_unique(
                who,
                CheckFinding {
                    location: Some(attempt.full_url(Some(&self.session.base_url))),
                    fix_hint: Some(
                        "Enforce object-level authorization checks on every resource endpoint."
                            .to_string(),
                    ),
                    counterexample: Some(trace_of(
                        format!("BOLA / ignored-auth on {path} ({who})"),
                        vec![
                            trace_step(&owner_read, "HTTP 200 as tenant A", before.summary()),
                            trace_step(&attempt, "HTTP 401, 403, or 404", answer.summary()),
                        ],
                        false,
                    )),
                    ..finding(
                        "V077",
                        intruder.rule,
                        label.clone(),
                        format!(
                            "resource created by tenant A was {action} by {who} with {} (expected 401/403/404)",
                            answer.summary()
                        ),
                    )
                },
            );
        }
        self.session.clean_up(mark).await;
    }
}

struct Intruder<'a> {
    who: &'static str,
    credential: Option<&'a str>,
    rule: &'static str,
}

fn expectation(law: LifecycleLaw, exchange: &Exchange) -> &'static str {
    match (law, exchange.is("GET")) {
        (LifecycleLaw::Create, true) => "HTTP 200 after creation",
        (LifecycleLaw::Delete, true) => "HTTP 404 or 410 after DELETE",
        (LifecycleLaw::Update, true) => "the updated values after an update",
        (_, false) => "HTTP 2xx",
    }
}

async fn accepts_creation(
    session: &LiveSession,
    group: &CrudResourceGroup,
    parents: &PathEnv,
    step: &SymbolicStep,
) -> bool {
    let mark = session.mark();
    let request = build_concrete_request(step, parents, session.auth.as_deref());
    let made = session.create(group, request, &[], true).await;
    session.clean_up(mark).await;
    matches!(made.observation.reply(), Reply::Applied | Reply::Accepted)
}

// ============================================================================
// Public Entry Point
// ============================================================================

/// Execute bidirectional differential refinement, contract validation, Segura
/// metamorphic relations, and (in [`DiffMode::Sandbox`]) stateful CRUD/security
/// checks against a live target URL.
///
/// Everything it reports as passed was sampled: a finite number of requests
/// that turned up no violation.
pub async fn check_against_live(
    registry: &MockRegistry,
    openapi_tables: &[Arc<OperationTable>],
    cfg: &DifferentialConfig,
    check_cfg: &CheckConfig,
) -> CheckReport {
    let start = Instant::now();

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

    let mut collector = OracleCollector::new(cfg, run_contract, run_differential);
    let session = LiveSession::new(
        &cfg.target_url,
        cfg.timeout_ms,
        cfg.mode,
        cfg.auth_a.as_deref(),
        cfg.seed,
    );
    match session {
        Some(session) if run_contract || run_differential => {
            check_operations(
                registry,
                &all_tables,
                &session,
                check_cfg.max_states,
                &mut collector,
            )
            .await;
        }
        Some(_) => {}
        None => collector.push_unique(
            "client",
            finding(
                "U070",
                "live-operation-unchecked",
                cfg.target_url.clone(),
                "no HTTP client could be set up",
            ),
        ),
    }

    // Optional active concurrency linearizability checks: writes, so sandbox only.
    if let Some(conc) = cfg.concurrency
        && conc > 1
        && run_linearizability
    {
        if cfg.mode == DiffMode::Sandbox {
            let lin_cfg = LinearizabilityConfig {
                timeout_ms: cfg.timeout_ms.max(2_000),
                max_endpoints: cfg.max_sequences.max(1),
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
            collector.sampled_ok += lin_report.sampled_ok_count;
            for f in lin_report.findings {
                if f.rule != "nothing-verified" {
                    let detail = f.message.clone();
                    collector.push_unique(&detail, f);
                }
            }
        } else {
            collector.push_unique(
                "concurrency-requires-sandbox",
                CheckFinding {
                    category: CheckCategory::Linearizability,
                    location: Some(cfg.target_url.clone()),
                    fix_hint: Some("Add `--sandbox` to `--concurrency` to execute concurrent write checks against a sandbox target.".to_string()),
                    ..finding(
                        "U080",
                        "concurrency-requires-sandbox",
                        cfg.target_url.clone(),
                        format!(
                            "Skipped concurrent write linearizability checks (concurrency={conc}) in Safe mode; add `--sandbox` to enable mutating concurrency probes."
                        ),
                    )
                },
            );
        }
    }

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

    CheckReport::from_outcome(
        CheckOutcome {
            findings: collector.findings,
            sampled_ok_count: collector.sampled_ok,
            elapsed_ms: u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX),
            ..CheckOutcome::default()
        },
        &effective_cfg,
    )
}

async fn check_operations(
    registry: &MockRegistry,
    tables: &[Arc<OperationTable>],
    session: &LiveSession,
    max_states: usize,
    collector: &mut OracleCollector<'_>,
) {
    let matcher = MockMatcher::new(registry.clone());
    let (discovered, patterns) = discover_operations(registry, tables);
    let groups = group_crud_resources(&discovered);
    let mut known = KnownIds::default();
    // Why an operation was not exercised, by label.
    let mut skipped: FxHashMap<String, String> = FxHashMap::default();

    // 1. Read-only GET checks (Tier 1 Availability, Tier 2 OpenAPI Contract,
    //    Tier 3 Bidirectional Refinement, Tier 4 ETag/If-None-Match, Tier 6 Segura MRs).
    //    Runs in both modes, collections before the items whose identifiers they supply.
    let mut get_ops: Vec<&DiscoveredOp> = discovered
        .iter()
        .filter(|op| op.method == Method::GET)
        .collect();
    get_ops.sort_by_key(|op| (op.params_with_prefix().len(), op.path_template.clone()));
    for op in get_ops {
        let env = match known.resolve(op) {
            Ok(env) => env,
            Err(reason) => {
                skipped.insert(op.label(), reason);
                continue;
            }
        };
        let group = groups
            .iter()
            .find(|g| canonical_path(&g.collection_path) == canonical_path(&op.path_template));
        let req = session.request(op, &env, None);
        let live = session.send(&req).await;
        let mock = execute_mock_request(&matcher, &req).await;

        if live.reply() == Reply::Applied
            && let Some(group) = group
            && let Some(id) = live
                .json
                .as_ref()
                .and_then(extract_list_items)
                .and_then(<[JsonValue]>::first)
                .and_then(|item| group.id_of(item))
        {
            known.record(&op.path_template, id);
        }

        let bound: FxHashSet<String> = env.into_values().collect();
        if collector.evaluate_exchange(op, &req, &live, mock.as_ref(), &bound) {
            let again = session.send(&req).await;
            collector.evaluate_exchange(op, &req, &again, mock.as_ref(), &bound);
        }
        if collector.run_differential && live.reply() == Reply::Applied {
            check_etag_conditional_get(session, op, &req, &live, collector).await;
            run_metamorphic_relations(session, op, group, &req, &live, collector).await;
        }
    }

    // 2. Stateful Sandbox checks (CRUD lifecycle, UseAfterFree, ResourceAvailability,
    //    NegativeDataRejection, Idempotency-Key, stale If-Match, CrossTenantBola).
    let is_sandbox = collector.cfg.mode == DiffMode::Sandbox && collector.run_differential;
    if is_sandbox {
        const VISITS: usize = 3;
        let creatable: Vec<&CrudResourceGroup> =
            groups.iter().filter(|g| g.create_op.is_some()).collect();
        let budget = collector.cfg.max_sequences.max(1);
        for group in creatable.iter().skip(budget) {
            for op in group.operations() {
                skipped.insert(
                    op.label(),
                    format!("max_sequences={budget} was used up by other collections"),
                );
            }
        }
        let visits: Vec<(usize, &CrudResourceGroup)> = (0..VISITS)
            .flat_map(|visit| creatable.iter().map(move |group| (visit, *group)))
            .take(budget)
            .collect();
        for (visit, group) in visits {
            run_sandbox_resource_checks(
                session,
                &matcher,
                &groups,
                group,
                &known,
                max_states,
                visit == 0,
                collector,
            )
            .await;
        }
        for found in session.finish(CheckCategory::Differential).await {
            collector.push_unique("cleanup", found);
        }
    }

    // 3. Name what was left out instead of passing over it.
    let mut by_reason: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for op in &discovered {
        let label = op.label();
        if collector.covered.contains(&label) || !(is_sandbox || op.method == Method::GET) {
            continue;
        }
        let reason = skipped
            .remove(&label)
            .unwrap_or_else(|| "no check could exercise it".to_string());
        by_reason.entry(reason).or_default().push(label);
    }
    if !patterns.is_empty() {
        by_reason.insert(
            "the mock matches a URL pattern and no specification supplies a real path".to_string(),
            patterns,
        );
    }
    for (reason, mut labels) in by_reason {
        labels.sort();
        labels.dedup();
        collector.push_unique(
            &reason,
            finding(
                "U070",
                "live-operation-unchecked",
                collector.cfg.target_url.clone(),
                format!("not exercised because {reason}: {}", labels.join(", ")),
            ),
        );
    }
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
