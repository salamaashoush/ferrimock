//! Answering one REST operation from the world.
//!
//! Everything an operation needs is worked out once, at build time, and kept on
//! a [`BoundOperation`]: which entity, which path capture holds its key, which
//! query parameters filter it, what its envelope looks like. A request then
//! costs a store read and a serialization, with no schema walking on the path.

use bytes::Bytes;
use http::StatusCode;
use lean_string::LeanString;
use rustc_hash::FxHashSet;
use serde_json::{Map as JsonMap, Value as JsonValue};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use super::paging::{self, PageView, Pagination};
use crate::core::world::algebra::{Mutation, Page, Selection};
use crate::core::world::model::{
    Cardinality, Carrier, EntityKey, EntityType, KeySource, Relation, ScalarKind, ValueSpec,
};
use crate::core::world::store::values::{self, ValueSeed, generate};
use crate::core::world::store::{ConditionalWrite, EntityStore, Record, Written};
use crate::core::{EntityQuery, World};
use crate::spec::bind::plan::RootPlan;
use crate::spec::infer::openapi::document::{Operation, OperationTable, SchemaRef};
use crate::spec::infer::openapi::schema::{Lens, answer_spec_of};
use crate::spec::validate::{
    CONTRACT_WARNINGS_HEADER, ContractValidator, ContractViolationRecord, ValidationDirection,
    ViolationLocation, format_warnings_header, record_violation,
};
use crate::types::{DynamicResponse, RequestContext};

/// The window a list answers with when the request asked for none.
use crate::core::world::algebra::DEFAULT_PAGE_SIZE;

/// How many members of a to-many link are written into a payload.
///
/// A schema saying a folder has items means the payload carries some, not all
/// of them — and a mock that materialised every one would turn a 200-instance
/// world into a megabyte of JSON per request.
const EMBEDDED_LIST_LEN: usize = 3;

/// How deep links are followed when writing a payload.
///
/// One level is what a real payload does: a folder carries its parent, and the
/// parent carries a key rather than another folder. Without a cap, `parent`
/// pointing at `Folder` never stops.
const MAX_EXPAND_DEPTH: usize = 1;

/// How far past that a chain of links is written out because each schema
/// requires the next. A schema that requires itself has no finite instance.
const MAX_REQUIRED_DEPTH: usize = 6;

/// How much of an API is answered from the store, and how much is invented.
#[derive(Debug, Default)]
pub struct Coverage {
    classified: Vec<String>,
    unclassified: Vec<String>,
    fallback_hits: AtomicU64,
}

impl Coverage {
    /// Operations answered from the store.
    #[must_use]
    pub fn classified(&self) -> &[String] {
        &self.classified
    }

    /// Operations answered from their declared response shape alone.
    #[must_use]
    pub fn unclassified(&self) -> &[String] {
        &self.unclassified
    }

    /// How many requests have been answered by the fallback so far.
    #[must_use]
    pub fn fallback_hits(&self) -> u64 {
        self.fallback_hits.load(Ordering::Relaxed)
    }

    /// The share of operations backed by the store, 0.0 to 1.0.
    #[must_use]
    pub fn ratio(&self) -> f64 {
        let total = self.classified.len() + self.unclassified.len();
        if total == 0 {
            return 1.0;
        }
        f64::from(u32::try_from(self.classified.len()).unwrap_or(u32::MAX))
            / f64::from(u32::try_from(total).unwrap_or(u32::MAX))
    }

    /// Count one operation as backed by the store or not.
    ///
    /// A viewer with nothing bound to it is not backed: the schema says a
    /// `User` comes back and nothing says which, so it answers from its
    /// declared shape like any unclassified operation. Counting it as
    /// classified would report a backend that answers `/me` when it does not.
    pub(super) fn record(&mut self, id: &str, plan: &RootPlan, viewer: Option<&LeanString>) {
        let answerable = match plan {
            RootPlan::Viewer { entity, members } => {
                viewer.is_some_and(|bound| bound == entity || members.contains(bound))
            }
            other => other.is_classified(),
        };
        if answerable {
            self.classified.push(id.to_string());
        } else {
            self.unclassified.push(id.to_string());
        }
    }
}

/// The parent a sub-resource list hangs off.
#[derive(Debug, Clone)]
pub struct ParentLink {
    pub entity: LeanString,
    /// The path parameter holding the parent's key.
    pub param: LeanString,
    /// The relation field on the parent holding the children.
    pub field: LeanString,
}

/// How many records are on a page that nobody asked a length for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageSize {
    /// The `default` that the document gives its parameter for it.
    Declared(usize),
    /// There are pages, and nothing says how long they are.
    Usual,
    /// The document has no parameter to ask for another page.
    Unpaged,
}

/// A path parameter as the client meant it.
fn path_param(ctx: &RequestContext, name: &str) -> Option<String> {
    ctx.captures
        .get(name)
        .map(|raw| crate::types::decode_path_part(raw).into_owned())
}

/// A query value as the client meant it.
///
/// `RequestContext` keeps the query string raw, because a matcher comparing
/// raw values is what the rest of the engine does. A *filter* is different: it
/// is compared against a stored value, and `?name=Ada%20Lovelace` matching
/// nothing is the kind of bug that reads as "filtering is broken".
///
/// `+` is a space, the way `URLSearchParams` and every form-urlencoded parser
/// read it — which is also what `curl --data-urlencode` and most client
/// libraries emit. A value that means a literal plus sends `%2B`, and the
/// substitution runs first so that still decodes to one.
fn decoded(value: &str) -> String {
    let spaced = value.replace('+', " ");
    match urlencoding::decode(&spaced) {
        Ok(decoded) => decoded.into_owned(),
        Err(_) => spaced,
    }
}

pub(super) type QueryMap = rustc_hash::FxHashMap<String, String>;

/// Cached successful response for an `Idempotency-Key`, paired with the
/// canonical hash of the original request body to reject key reuse with a
/// different payload.
#[derive(Debug, Clone)]
pub(super) struct StoredReplay {
    body_hash: u64,
    status: u16,
    body: Bytes,
}

/// Take the lists of `later`, and leave what is said about all pages alike.
fn turn_page(value: &mut JsonValue, later: JsonValue) {
    match (value, later) {
        (JsonValue::Object(fields), JsonValue::Object(later)) => {
            for (name, held) in later {
                if held.is_array() && fields.contains_key(&name) {
                    fields.insert(name, held);
                }
            }
        }
        (value @ JsonValue::Array(_), later) => *value = later,
        _ => {}
    }
}

/// Cut the list a value is, or holds, to the page that was asked for.
fn shorten(value: &mut JsonValue, limit: usize) {
    match value {
        JsonValue::Array(items) => items.truncate(limit),
        JsonValue::Object(fields) => {
            for held in fields.values_mut() {
                if let JsonValue::Array(items) = held {
                    items.truncate(limit);
                }
            }
        }
        _ => {}
    }
}

/// Whether a request is described by a schema that answers are described by.
///
/// `required` there is about the answer: documents reuse one `Note` for both,
/// with an `id` and a `created_at` that no client sends. Which of its fields
/// that excuses is for [`BoundOperation::fills_in`] to say.
fn takes_what_it_answers(table: &OperationTable, operation: &Operation) -> bool {
    let Some(taken) = operation.request_body.as_ref().and_then(SchemaRef::name) else {
        return false;
    };
    table.operations.iter().any(|other| {
        other
            .responses
            .iter()
            .filter_map(|response| response.schema.as_ref()?.name())
            .any(|answered| answered == taken)
    })
}

/// What a write is answered with that does not answer with a record.
#[derive(Debug, Clone)]
pub enum Acknowledgement {
    /// The example of the document, which is what it always is.
    Example(JsonValue),
    Shape(Arc<ValueSpec>),
}

/// One operation, ready to answer.
pub struct BoundOperation {
    pub id: LeanString,
    pub method: http::Method,
    pub path: LeanString,
    pub summary: Option<LeanString>,
    pub plan: RootPlan,
    pub status: StatusCode,
    pub content_type: LeanString,
    pub(super) world: Arc<World>,
    pub(super) coverage: Arc<Coverage>,
    /// The response shape, for the rung that answers from it alone.
    pub(super) declared: Option<Arc<ValueSpec>>,
    /// The properties this operation's own response schema declares.
    ///
    /// Entities merge across schemas so the store holds every field; a
    /// response carries only what its own document described. `None` where the
    /// document described no object to project onto.
    pub(super) projection: Option<rustc_hash::FxHashSet<LeanString>>,
    /// The property of the response that holds the records, when it is wrapped.
    pub(super) payload_field: Option<LeanString>,
    /// What the operation does to the record it is asked for, besides what the
    /// request says: the `x-sets` of its document.
    pub(super) sets: JsonMap<String, JsonValue>,
    pub(super) replaces: bool,
    pub(super) acknowledges: Option<Acknowledgement>,
    /// The key of the record that the path is about without saying so.
    pub(super) record: Option<String>,
    /// Property name to what it holds, when a response is wrapped.
    pub(super) envelope: Vec<(LeanString, paging::EnvelopeSlot)>,
    pub(super) parent: Option<ParentLink>,
    pub(super) pagination: Pagination,
    pub(super) page_size: PageSize,
    /// The document, for what is only looked up when a request fails.
    pub(super) table: Arc<OperationTable>,
    /// Query parameters naming a field of the entity, with the kind to read
    /// their values as — a query string is all strings, and a store comparing
    /// `"5"` against `5` matches nothing.
    pub(super) filterable: Vec<(LeanString, ScalarKind)>,
    /// What the mount asked for beyond answering. Empty for replay, whatever
    /// the mount said.
    pub(super) behaviour: crate::config::serve::Behaviour,
    /// Per-key serialized in-flight slot and cached answer for `Idempotency-Key`.
    ///
    /// A retry after a timeout — or two concurrent duplicate POSTs — serializes
    /// on the per-key mutex so at most one creation executes, identical retries
    /// replay the exact response, and mismatched payloads receive 422.
    pub(super) replayed: dashmap::DashMap<String, Arc<parking_lot::Mutex<Option<StoredReplay>>>>,
    /// Shared OpenAPI contract validator when `behaviour.validate != Off`.
    pub(super) validator: Option<Arc<ContractValidator>>,
    /// Index of this operation inside `validator.table().operations`.
    pub(super) operation_index: usize,
}

impl BoundOperation {
    /// Whether answering this operation reads a request header.
    ///
    /// Declared per operation so a mount that does not read one never pays to
    /// marshal a header map. Who is asking arrives in a header and nowhere
    /// else, and so do the tags a conditional request names.
    #[must_use]
    pub const fn reads_headers(&self) -> bool {
        matches!(self.plan, RootPlan::Viewer { .. })
            || self.behaviour.conditional
            || self.behaviour.idempotency
            || !self.behaviour.validate.is_off()
    }

    /// Answer one request.
    pub fn answer(&self, ctx: &RequestContext) -> DynamicResponse {
        let mode = self.behaviour.validate;
        let mut warn_messages: Vec<String> = Vec::new();
        let req_path = if ctx.path.is_empty() {
            self.path.as_str()
        } else {
            ctx.path.as_str()
        };

        if mode.validates_request()
            && let Some(validator) = &self.validator
            && let Some(operation) = validator.table().operations.get(self.operation_index)
        {
            // Clients leave the header out all the time, and servers read the
            // body anyway. Only `strict` and `warn` hold them to it.
            let lenient = mode == crate::config::serve::ValidationMode::Request;
            let unsaid = lenient.then_some("application/json");
            let mut errors = validator.validate_request_assuming(operation, ctx, unsaid);
            if lenient && !errors.is_empty() && takes_what_it_answers(validator.table(), operation)
            {
                errors.retain(|e| {
                    e.keyword != "required"
                        || e.location != ViolationLocation::Body
                        || !self.fills_in(e.pointer.trim_start_matches('/'))
                });
            }
            if !errors.is_empty() {
                let record = ContractViolationRecord::new(
                    self.id.as_str(),
                    self.method.as_str(),
                    req_path,
                    ValidationDirection::Request,
                    StatusCode::BAD_REQUEST.as_u16(),
                    errors,
                );
                if mode.is_warn() {
                    warn_messages.extend(record.summary_lines());
                }
                let reject = mode.rejects_request();
                let problem = reject.then(|| {
                    super::protocol::contract_problem_response(
                        StatusCode::BAD_REQUEST,
                        self.id.as_str(),
                        ValidationDirection::Request,
                        &record.errors,
                    )
                });
                record_violation(&self.world, record);
                if let Some(response) = problem {
                    return response;
                }
            }
        }

        let mut answered = self.answer_idempotent(ctx);

        if mode.validates_response()
            && let Some(validator) = &self.validator
            && let Some(operation) = validator.table().operations.get(self.operation_index)
        {
            let status = answered.status.unwrap_or(self.status);
            let response_ct = answered
                .headers
                .as_ref()
                .and_then(|headers| {
                    headers
                        .iter()
                        .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
                        .map(|(_, v)| v.as_str())
                })
                .or(Some(self.content_type.as_str()));
            let errors =
                validator.validate_response(operation, status, response_ct, &answered.body);
            if !errors.is_empty() {
                let record = ContractViolationRecord::new(
                    self.id.as_str(),
                    self.method.as_str(),
                    req_path,
                    ValidationDirection::Response,
                    status.as_u16(),
                    errors,
                );
                if mode.is_warn() {
                    warn_messages.extend(record.summary_lines());
                }
                let reject = mode.rejects_response();
                let problem = reject.then(|| {
                    super::protocol::contract_problem_response(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        self.id.as_str(),
                        ValidationDirection::Response,
                        &record.errors,
                    )
                });
                record_violation(&self.world, record);
                if let Some(response) = problem {
                    return response;
                }
            }
        }

        if !warn_messages.is_empty() {
            answered
                .headers
                .get_or_insert_with(Default::default)
                .insert(
                    CONTRACT_WARNINGS_HEADER.to_string(),
                    format_warnings_header(&warn_messages),
                );
        }

        answered
    }

    /// Execute the operation with per-`Idempotency-Key` serialization so
    /// concurrent duplicate requests cannot double-create resources and reusing
    /// a key with a different canonical payload returns `422 Unprocessable Entity`.
    fn answer_idempotent(&self, ctx: &RequestContext) -> DynamicResponse {
        if !self.behaviour.idempotency || self.method == http::Method::GET {
            return self.tagged(self.answer_plan(ctx), ctx);
        }
        let Some(key) = super::protocol::header(ctx, "idempotency-key") else {
            return self.tagged(self.answer_plan(ctx), ctx);
        };

        let body_hash = canonical_body_hash(ctx);
        // Drop the DashMap entry guard before acquiring the per-key mutex so
        // unrelated keys never contend on a DashMap shard lock.
        let slot = Arc::clone(
            self.replayed
                .entry(key.to_string())
                .or_insert_with(|| Arc::new(parking_lot::Mutex::new(None)))
                .value(),
        );
        let mut guard = slot.lock();

        if let Some(held) = guard.as_ref() {
            if held.body_hash != body_hash {
                return self.failure(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "idempotency key was already used with a different request payload",
                );
            }
            return DynamicResponse {
                status: StatusCode::from_u16(held.status).ok(),
                headers: Some(
                    std::iter::once(("idempotent-replay".to_string(), "true".to_string()))
                        .collect(),
                ),
                body: held.body.clone(),
                ..DynamicResponse::default()
            };
        }

        let answered = self.tagged(self.answer_plan(ctx), ctx);
        let status = answered.status.unwrap_or(self.status);
        // A failure is not an answer worth replaying: the client is meant to
        // retry it and get a different one.
        if status.is_success() {
            *guard = Some(StoredReplay {
                body_hash,
                status: status.as_u16(),
                body: answered.body.clone(),
            });
        }
        answered
    }

    /// Give an answer its own tag, and hand back a 304 to a client that
    /// already has that representation.
    fn tagged(&self, answered: DynamicResponse, ctx: &RequestContext) -> DynamicResponse {
        use super::protocol::{etag_of, header, matches_tag};

        if !self.behaviour.conditional || answered.status.is_some_and(|s| s.is_client_error()) {
            return answered;
        }
        let Ok(body) = serde_json::from_slice::<JsonValue>(&answered.body) else {
            return answered;
        };
        let etag = etag_of(&body);

        if matches!(self.method, http::Method::GET | http::Method::HEAD)
            && header(ctx, "if-none-match").is_some_and(|held| matches_tag(held, &etag))
        {
            return DynamicResponse {
                status: Some(StatusCode::NOT_MODIFIED),
                headers: Some(std::iter::once(("etag".to_string(), etag)).collect()),
                body: Bytes::new(),
                ..DynamicResponse::default()
            };
        }

        let mut answered = answered;
        answered
            .headers
            .get_or_insert_with(Default::default)
            .insert("etag".to_string(), etag);
        answered
    }

    fn answer_plan(&self, ctx: &RequestContext) -> DynamicResponse {
        let Some(key) = &self.record else {
            return self.answer_as_planned(ctx);
        };
        let mut about = ctx.clone();
        about
            .captures
            .insert(super::classify::KEY_OF_RECORD.to_string(), key.clone());
        self.answer_as_planned(&about)
    }

    fn answer_as_planned(&self, ctx: &RequestContext) -> DynamicResponse {
        let world = &self.world;
        match &self.plan {
            RootPlan::Get {
                entity,
                members,
                key_arg,
            } => self.answer_get(entity, members, key_arg, ctx),

            RootPlan::Viewer { entity, members } => self.answer_viewer(entity, members, ctx),

            RootPlan::List { entity, .. } => self.answer_list(entity, ctx),

            RootPlan::Create { entity, .. } => {
                let mut values = self.input_values(ctx);
                // What is made at `/users/7/posts` is a post of user 7.
                if let Some(parent) = &self.parent
                    && let Some(key) = path_param(ctx, parent.param.as_str())
                    && let Some(field) = world.store().owner_field(entity, &parent.entity)
                    && let Some(values) = values.as_object_mut()
                    && !values.contains_key(field.as_str())
                {
                    let kind = world
                        .store()
                        .graph()
                        .get(&parent.entity)
                        .and_then(key_kind_of)
                        .unwrap_or(ScalarKind::String);
                    values.insert(field.to_string(), values::key_json(&kind, &key));
                }
                match world.create(entity.as_str(), values) {
                    Ok(record) => {
                        let made = record
                            .get("id")
                            .and_then(JsonValue::as_str)
                            .map(str::to_string);
                        let mut answered = self.done(|| self.wrap_one(entity, record));
                        // Where the thing that was just made now lives. A
                        // client that follows it is doing what the status code
                        // told it to.
                        if let Some(key) = made {
                            answered
                                .headers
                                .get_or_insert_with(Default::default)
                                .insert("location".to_string(), self.created_at(&key));
                        }
                        answered
                    }
                    Err(error) => self.failure(StatusCode::BAD_REQUEST, &error.to_string()),
                }
            }

            RootPlan::Update {
                entity, key_arg, ..
            } => {
                let store = self.world.store();
                let Some(entity_key) = Self::addressed_key(&store, entity.as_str(), key_arg, ctx)
                else {
                    return self.failure(
                        StatusCode::BAD_REQUEST,
                        &format!("`{key_arg}` is missing from the path"),
                    );
                };
                let key_text = entity_key.to_string();
                let values = self.input_values(ctx);
                let if_match = (self.behaviour.conditional
                    && !matches!(self.method, http::Method::GET | http::Method::HEAD))
                .then(|| super::protocol::header(ctx, "if-match"))
                .flatten();
                // PUT replaces, PATCH merges. The two are the same call with a
                // different mutation, which is the whole difference.
                let mutation = if self.replaces {
                    Mutation::Replace {
                        key: entity_key,
                        values,
                    }
                } else {
                    Mutation::Patch {
                        key: entity_key,
                        values,
                    }
                };
                let outcome = if let Some(named) = if_match {
                    store.apply_if(entity.as_str(), mutation, |existing| {
                        let held = existing.entity.clone();
                        let representation =
                            self.wrap_payload(self.expand_with(&store, &held, existing.clone(), 0));
                        super::protocol::matches_tag(
                            named,
                            &super::protocol::etag_of(&representation),
                        )
                    })
                } else {
                    store
                        .apply(entity.as_str(), mutation)
                        .map(ConditionalWrite::Applied)
                };
                match outcome {
                    Ok(ConditionalWrite::PreconditionFailed) => self.failure(
                        StatusCode::PRECONDITION_FAILED,
                        "the representation has moved on since the tag you named",
                    ),
                    Ok(ConditionalWrite::Applied(Written::Updated(record))) => {
                        self.done(|| self.wrap_one(entity, JsonValue::Object(record.fields)))
                    }
                    Ok(_) => {
                        self.failure(StatusCode::INTERNAL_SERVER_ERROR, "unexpected write result")
                    }
                    // A write the world's own state refuses is a conflict, not
                    // a missing record: the record is right there, and what it
                    // holds is the reason the write cannot land.
                    Err(crate::FerrimockError::Conflict(why)) => {
                        self.failure(StatusCode::CONFLICT, &why)
                    }
                    Err(_) => self.not_found(entity, &key_text),
                }
            }

            RootPlan::Delete {
                entity, key_arg, ..
            } => {
                let store = self.world.store();
                let Some(entity_key) = Self::addressed_key(&store, entity.as_str(), key_arg, ctx)
                else {
                    return self.failure(
                        StatusCode::BAD_REQUEST,
                        &format!("`{key_arg}` is missing from the path"),
                    );
                };
                let key_text = entity_key.to_string();
                let if_match = (self.behaviour.conditional
                    && !matches!(self.method, http::Method::GET | http::Method::HEAD))
                .then(|| super::protocol::header(ctx, "if-match"))
                .flatten();
                let mut removed: Option<Record> = None;
                let outcome = store.apply_if(
                    entity.as_str(),
                    Mutation::Remove { key: entity_key },
                    |existing| {
                        if let Some(named) = if_match {
                            let held = existing.entity.clone();
                            let representation = self.wrap_payload(self.expand_with(
                                &store,
                                &held,
                                existing.clone(),
                                0,
                            ));
                            if !super::protocol::matches_tag(
                                named,
                                &super::protocol::etag_of(&representation),
                            ) {
                                return false;
                            }
                        }
                        if self.status != StatusCode::NO_CONTENT {
                            removed = Some(existing.clone());
                        }
                        true
                    },
                );
                match outcome {
                    Ok(ConditionalWrite::PreconditionFailed) => self.failure(
                        StatusCode::PRECONDITION_FAILED,
                        "the representation has moved on since the tag you named",
                    ),
                    Ok(ConditionalWrite::Applied(_)) if self.status == StatusCode::NO_CONTENT => {
                        DynamicResponse {
                            status: Some(self.status),
                            body: Bytes::new(),
                            ..DynamicResponse::default()
                        }
                    }
                    Ok(ConditionalWrite::Applied(_)) => self.done(|| {
                        let expanded = removed.map_or(JsonValue::Null, |record| {
                            self.expand_with(&store, entity.as_str(), record, 0)
                        });
                        self.wrap_payload(expanded)
                    }),
                    Err(crate::FerrimockError::Conflict(why)) => {
                        self.failure(StatusCode::CONFLICT, &why)
                    }
                    Err(_) => self.not_found(entity, &key_text),
                }
            }

            RootPlan::Unclassified => {
                self.coverage.fallback_hits.fetch_add(1, Ordering::Relaxed);
                self.ok(&self.declared_value(ctx))
            }
        }
    }

    /// Answer `/me` as the caller rather than as record zero.
    ///
    /// Which instance a credential is comes from the credential, so the same
    /// token is the same person on every request and two tokens are two
    /// people. With no viewer declared the endpoint is not answerable at all:
    /// the schema says a `User` comes back and nothing says which, so it is
    /// counted as unclassified rather than answered wrongly.
    fn answer_viewer(
        &self,
        entity: &LeanString,
        members: &[LeanString],
        ctx: &RequestContext,
    ) -> DynamicResponse {
        use crate::core::world::viewer::{Credential, challenge};

        let store = self.world.store();
        let targets = concrete_or(entity, members);
        let Some(bound) = self.world.viewer().filter(|held| targets.contains(held)) else {
            self.coverage.fallback_hits.fetch_add(1, Ordering::Relaxed);
            return self.ok(&self.declared_value(ctx));
        };

        let credential = Credential::read(&ctx.headers);
        if credential == Credential::Absent {
            let mut refused = self.failure(StatusCode::UNAUTHORIZED, "no credential was presented");
            refused.headers = Some(
                std::iter::once(("www-authenticate".to_string(), challenge().to_string()))
                    .collect(),
            );
            return refused;
        }

        let keys = store.keys(bound.as_str());
        let record = credential
            .bound_to(store.seed(), bound.as_str(), &keys)
            .and_then(|key| store.get(bound.as_str(), &key));
        match record {
            Some(record) => {
                let held = record.entity.clone();
                let value = self.expand_with(&store, &held, record, 0);
                self.ok(&self.wrap_payload(value))
            }
            None => self.failure(StatusCode::NOT_FOUND, "the credential names nobody"),
        }
    }

    fn answer_get(
        &self,
        entity: &LeanString,
        members: &[LeanString],
        key_arg: &LeanString,
        ctx: &RequestContext,
    ) -> DynamicResponse {
        let store = self.world.store();
        let targets = concrete_or(entity, members);

        let record = if key_arg.is_empty() {
            targets.iter().find_map(|target| {
                store
                    .keys(target.as_str())
                    .first()
                    .and_then(|key| store.get(target.as_str(), key))
            })
        } else {
            if !ctx.captures.contains_key(key_arg.as_str()) {
                return self.failure(
                    StatusCode::BAD_REQUEST,
                    &format!("`{key_arg}` is missing from the path"),
                );
            }
            targets.iter().find_map(|target| {
                let key = Self::addressed_key(&store, target.as_str(), key_arg, ctx)?;
                store.get(target.as_str(), &key)
            })
        };

        match record {
            Some(record) => {
                let entity = record.entity.clone();
                let value = self.expand_with(&store, &entity, record, 0);
                self.ok(&self.wrap_payload(value))
            }
            None => self.not_found(
                entity,
                &self
                    .addressed_text(entity, key_arg, ctx)
                    .unwrap_or_default(),
            ),
        }
    }

    fn answer_list(&self, entity: &LeanString, ctx: &RequestContext) -> DynamicResponse {
        let query = self.query_of(ctx);

        let page = match &self.parent {
            Some(parent) => {
                let Some(key) = path_param(ctx, parent.param.as_str()) else {
                    return self.failure(
                        StatusCode::BAD_REQUEST,
                        &format!("`{}` is missing from the path", parent.param),
                    );
                };
                self.world
                    .related(parent.entity.as_str(), &key, parent.field.as_str(), &query)
            }
            None => self.world.list(entity.as_str(), &query),
        };

        let mut page = match page {
            Ok(page) => page,
            Err(error) => return self.failure(StatusCode::BAD_REQUEST, &error.to_string()),
        };

        let store = self.world.store();
        self.hold_back_the_lag(&store, entity, &mut page);
        let records: Vec<JsonValue> = page
            .records
            .iter()
            .map(|value| self.expand_object(&store, entity, value.clone(), 0))
            .collect();

        if self.envelope.is_empty() {
            return self.ok(&JsonValue::Array(records));
        }

        let view = PageView {
            total: page.total,
            skip: query.skip,
            limit: query.limit,
            shown: records.len(),
            path: &ctx.path,
            query: &ctx.query,
            names: &self.pagination,
        };
        let invent = |name: &str, spec: &ValueSpec| self.invent(name, spec);
        let wrapper = paging::wrap(&self.envelope, &mut Some(records), &view, &invent);
        self.ok(&JsonValue::Object(wrapper))
    }

    /// The key a request addresses, assembled from every path parameter the
    /// entity's key is made of.
    ///
    /// A key of one part is the ordinary case and reads straight off its
    /// capture. A key of several — `/repos/{owner}/{repo}` — is only fully
    /// addressed by all of them, and taking the last one alone would answer
    /// with whichever repo happened to be first.
    fn addressed_key(
        store: &Arc<EntityStore>,
        entity: &str,
        key_arg: &LeanString,
        ctx: &RequestContext,
    ) -> Option<EntityKey> {
        let graph = store.graph();
        let Some(definition) = graph.get(entity) else {
            return path_param(ctx, key_arg.as_str()).map(|key| EntityKey::single(key.as_str()));
        };
        if definition.key.len() <= 1 {
            let asked = path_param(ctx, key_arg.as_str())?;
            let key = EntityKey::single(asked.as_str());
            if definition.aliases.is_empty() || store.get(entity, &key).is_some() {
                return Some(key);
            }
            let is_it = |record: &Record| {
                definition.aliases.iter().any(|name| {
                    record
                        .get(name)
                        .and_then(key_text)
                        .is_some_and(|held| held == asked)
                })
            };
            let mut known = store.keys(entity).into_iter();
            let found = known.find(|key| store.get(entity, key).is_some_and(|held| is_it(&held)));
            return Some(found.unwrap_or(key));
        }

        let mut parts = Vec::with_capacity(definition.key.len());
        for part in definition.key.iter() {
            let capture = match &part.source {
                KeySource::PathParam(name) => path_param(ctx, name.as_str()),
                KeySource::Field(name) => {
                    path_param(ctx, name.as_str()).or_else(|| path_param(ctx, key_arg.as_str()))
                }
            }?;
            parts.push(LeanString::from(capture.as_str()));
        }
        Some(EntityKey::from_parts(parts))
    }

    /// The key a write addresses, in the text form the world reads.
    fn addressed_text(
        &self,
        entity: &LeanString,
        key_arg: &LeanString,
        ctx: &RequestContext,
    ) -> Option<String> {
        let store = self.world.store();
        Self::addressed_key(&store, entity.as_str(), key_arg, ctx).map(|key| key.to_string())
    }

    /// What a request body says to write.
    fn input_values(&self, ctx: &RequestContext) -> JsonValue {
        let Some(body) = ctx.body.as_deref() else {
            return JsonValue::Object(self.sets.clone());
        };
        if !self.sets.is_empty() {
            return JsonValue::Object(self.action_values(body));
        }
        let parsed: JsonValue = match serde_json::from_str(body) {
            Ok(value) => value,
            Err(_) => return JsonValue::Object(JsonMap::new()),
        };

        // A body that wraps the entity (`{ "folder": { … } }`) means the
        // wrapper's contents, not the wrapper.
        let envelope = match &self.plan {
            RootPlan::Create { input_arg, .. } | RootPlan::Update { input_arg, .. } => {
                input_arg.as_deref()
            }
            _ => None,
        };
        match envelope {
            Some(field) => parsed.get(field).cloned().unwrap_or(parsed),
            None => parsed,
        }
    }

    /// What an action writes: what it always does, and what of the request is
    /// a field of the record. The rest of a request is about the action.
    fn action_values(&self, body: &str) -> JsonMap<String, JsonValue> {
        let store = self.world.store();
        let entity = self.plan.entity().and_then(|name| store.graph().get(name));
        let mut values = match serde_json::from_str(body) {
            Ok(JsonValue::Object(sent)) => sent,
            _ => JsonMap::new(),
        };
        values.retain(|name, _| entity.is_some_and(|entity| entity.field(name).is_some()));
        values.extend(self.sets.clone());
        values
    }

    /// How many records a list has on a page when the request does not say.
    fn usual_limit(&self) -> Option<usize> {
        match self.page_size {
            PageSize::Declared(size) => Some(size),
            PageSize::Usual => Some(DEFAULT_PAGE_SIZE),
            // All of them, where somebody chose how many there are. A number
            // that was made up would make for an answer of any length.
            PageSize::Unpaged => {
                let entity = self.plan.entity()?;
                (!self.world.store().is_sized(entity.as_str())).then_some(DEFAULT_PAGE_SIZE)
            }
        }
    }

    /// How many records there are up to one whose key was given as the cursor.
    fn position_after(&self, key: &str) -> Option<usize> {
        let entity = self.plan.entity()?;
        let key = self.world.entity_key(entity.as_str(), key);
        let keys = self.world.store().keys(entity.as_str());
        keys.iter().position(|held| *held == key).map(|at| at + 1)
    }

    /// Read the request's query string as a store query.
    fn query_of(&self, ctx: &RequestContext) -> EntityQuery {
        let mut query = EntityQuery {
            limit: self.usual_limit(),
            ..EntityQuery::default()
        };

        if let Some(limit) = Pagination::value_of(&self.pagination.limit, &ctx.query)
            && let Ok(limit) = limit.parse::<usize>()
        {
            query.limit = Some(limit);
        }
        if let Some(offset) = Pagination::value_of(&self.pagination.offset, &ctx.query)
            && let Ok(offset) = offset.parse::<usize>()
        {
            query.skip = offset;
        } else if let Some(page) = Pagination::value_of(&self.pagination.page, &ctx.query)
            && let Ok(page) = page.parse::<usize>()
        {
            // Pages are 1-based wherever they are offered. A page number past
            // what the offset can hold saturates rather than wrapping: the
            // request is nonsense either way, and a client must not be able to
            // decide whether a worker panics.
            query.skip = page
                .saturating_sub(1)
                .saturating_mul(query.limit.unwrap_or(DEFAULT_PAGE_SIZE));
        } else if let Some(cursor) = Pagination::value_of(&self.pagination.cursor, &ctx.query) {
            let cursor = decoded(cursor);
            query.skip = paging::position_in(&cursor)
                .or_else(|| self.position_after(&cursor))
                .unwrap_or(0);
        }
        if let Some(sort) = Pagination::value_of(&self.pagination.sort, &ctx.query) {
            query.sort = decoded(sort)
                .split(',')
                .map(str::trim)
                .map(sort_key)
                .collect();
        }

        for (name, value) in &ctx.query {
            // `size[gt]=5` is a spelling of the operator syntax the world
            // already takes, not a filter language of its own.
            let (field, operator) = match name.split_once('[') {
                Some((field, rest)) => (field, rest.strip_suffix(']')),
                None => (name.as_str(), None),
            };
            let Some((_, kind)) = self
                .filterable
                .iter()
                .find(|(candidate, _)| candidate == field)
            else {
                continue;
            };
            let typed = typed_value(&decoded(value), kind);
            let entry = match operator {
                Some(operator) => {
                    let mut wrapper = JsonMap::new();
                    wrapper.insert(operator.to_string(), typed);
                    JsonValue::Object(wrapper)
                }
                None => typed,
            };
            query.filter.insert(field.to_string(), entry);
        }

        query
    }

    /// A record as a payload, with the links the schema declared written out.
    fn expand(&self, entity: &str, record: JsonValue, depth: usize) -> JsonValue {
        let store = self.world.store();
        self.expand_object(&store, entity, record, depth)
    }

    fn expand_with(
        &self,
        store: &Arc<EntityStore>,
        entity: &str,
        record: Record,
        depth: usize,
    ) -> JsonValue {
        self.expand_object(store, entity, JsonValue::Object(record.fields), depth)
    }

    fn expand_object(
        &self,
        store: &Arc<EntityStore>,
        entity: &str,
        record: JsonValue,
        depth: usize,
    ) -> JsonValue {
        let JsonValue::Object(mut fields) = record else {
            return record;
        };
        // The record holds every field the merged entity has; the response
        // carries what this document declared. Only the answer itself is
        // narrowed — an expansion below it answers to its own schema, which
        // this operation never described.
        let shown = self.projection.as_ref().filter(|_| depth == 0);
        let is_shown = |name: &str| shown.is_none_or(|shown| shown.contains(name));
        let graph = store.graph();
        let definition = graph.get(entity);
        // Read before the fields are narrowed, which may leave the key out.
        let key = definition.and_then(|definition| key_of(definition, &fields));
        fields.retain(|name, _| is_shown(name));
        let (Some(definition), Some(key)) = (definition, key) else {
            return JsonValue::Object(fields);
        };

        for (field, relation) in definition.relations() {
            if !is_shown(&field.name) {
                continue;
            }
            match &relation.carrier {
                // The field already holds the target's key, which is what the
                // schema said it holds. A carrier naming a *different* field is
                // the other case: the key lives on the sibling, and this field
                // is the object the document declared.
                Carrier::ForeignKey(_) if relation.carrier.is_inline_key(&field.name) => continue,
                // The sub-path serves these; they were never in the payload.
                Carrier::Subresource(_) => {
                    fields.remove(field.name.as_str());
                    continue;
                }
                Carrier::ForeignKey(_) | Carrier::Embedded | Carrier::Connection(_) => {}
            }

            if depth > MAX_EXPAND_DEPTH {
                if !field.required {
                    fields.remove(field.name.as_str());
                    continue;
                }
                if field.nullable {
                    fields.insert(field.name.to_string(), JsonValue::Null);
                    continue;
                }
            }
            if depth >= MAX_EXPAND_DEPTH {
                // The schema said this field holds an object, so it holds one
                // whatever the depth cap decides — carrying only the key, the
                // way real APIs return a mini representation. Leaving the raw
                // key here would make the field a string at one depth and an
                // object at another, which is worse than either.
                let carrier = relation.carrier.key_field(&field.name);
                let value = fields
                    .get(carrier.as_str())
                    .and_then(key_text)
                    .map(|key| relation.shown_of(self.brief(store, relation, &key, depth)));
                match (value, relation.cardinality) {
                    (Some(value), Cardinality::One) => {
                        fields.insert(field.name.to_string(), value);
                    }
                    (_, Cardinality::Many) => {
                        fields.insert(field.name.to_string(), JsonValue::Array(Vec::new()));
                    }
                    (None, Cardinality::One) => {}
                }
                continue;
            }

            let take = if relation.cardinality == Cardinality::One {
                1
            } else {
                EMBEDDED_LIST_LEN
            };
            let selection = Selection {
                page: Page::Offset { skip: 0, take },
                ..Selection::new()
            };
            let Ok(page) = store.related(entity, &key, field.name.as_str(), &selection) else {
                continue;
            };

            let mut linked: Vec<JsonValue> = page
                .records
                .into_iter()
                .map(|record| {
                    let target = record.entity.clone();
                    let linked = self.expand_with(store, target.as_str(), record, depth + 1);
                    relation.shown_of(linked)
                })
                .collect();

            let value = if relation.cardinality == Cardinality::One {
                linked.pop().unwrap_or(JsonValue::Null)
            } else {
                JsonValue::Array(linked)
            };
            fields.insert(field.name.to_string(), value);
        }

        let ordinal = path_ordinal(&key.to_string());
        for field in &definition.fields {
            if field.relation().is_none()
                && let Some(value) = fields.get_mut(field.name.as_str())
            {
                self.link(store, &field.value, value, ordinal, depth + 1);
            }
        }
        JsonValue::Object(fields)
    }

    /// A linked record where the expansion stops: its key, and what else its
    /// schema requires of it.
    fn brief(
        &self,
        store: &Arc<EntityStore>,
        relation: &Relation,
        key: &str,
        depth: usize,
    ) -> JsonValue {
        let graph = store.graph();
        let target = relation.target.as_str();
        let definition = graph.get(target);
        let record = definition
            .filter(|held| depth < MAX_REQUIRED_DEPTH && held.fields.iter().any(|f| f.required))
            .and_then(|held| {
                let record = store.get(target, &self.world.entity_key(target, key))?;
                Some((held, record))
            });
        let Some((definition, mut record)) = record else {
            return mini_representation(graph, relation, key);
        };
        record.fields.retain(|name, _| {
            definition.key.iter().any(|part| part.field == *name)
                || definition.field(name).is_some_and(|field| field.required)
        });
        self.expand_with(store, target, record, depth.max(MAX_EXPAND_DEPTH) + 1)
    }

    fn wrap_one(&self, entity: &LeanString, record: JsonValue) -> JsonValue {
        self.wrap_payload(self.expand(entity.as_str(), record, 0))
    }

    /// Put a single answer back inside the envelope the response declared.
    fn wrap_payload(&self, value: JsonValue) -> JsonValue {
        let Some(field) = &self.payload_field else {
            return value;
        };
        let mut value = Some(value);
        let mut wrapper = JsonMap::new();
        for (name, slot) in &self.envelope {
            let held = match slot {
                paging::EnvelopeSlot::Records => value.take().unwrap_or_default(),
                paging::EnvelopeSlot::Declared(spec) => self.invent(name, spec),
                // Says something about a page, and this is one record.
                _ => continue,
            };
            wrapper.insert(name.to_string(), held);
        }
        if let Some(value) = value {
            wrapper.insert(field.to_string(), value);
        }
        JsonValue::Object(wrapper)
    }

    /// The value of a field in an envelope that says nothing about its records.
    fn invent(&self, name: &str, spec: &ValueSpec) -> JsonValue {
        let store = self.world.store();
        let seed = ValueSeed::new(store.seed(), self.id.as_str(), 0);
        let mut value = generate(spec, name, seed);
        self.link(&store, spec, &mut value, 0, 1);
        value
    }

    /// An operation nothing could be inferred about still has to answer, and
    /// it answers from the shape its own document declared.
    fn declared_value(&self, ctx: &RequestContext) -> JsonValue {
        let Some(declared) = &self.declared else {
            return JsonValue::Object(JsonMap::new());
        };
        // Seeded by the path actually requested, so the same call answers the
        // same way twice and two different ones do not collide.
        let ordinal = path_ordinal(&ctx.path);
        let from = |ordinal: u64| {
            let seed = ValueSeed::new(self.world.seed(), self.id.as_str(), ordinal);
            let mut value = generate(declared, self.id.as_str(), seed);
            self.link(&self.world.store(), declared, &mut value, ordinal, 1);
            value
        };
        let mut value = from(ordinal);
        let query = self.query_of(ctx);
        if query.skip > 0 {
            let skipped = u64::try_from(query.skip).unwrap_or(u64::MAX);
            turn_page(&mut value, from(ordinal.wrapping_add(skipped)));
        }
        if let Some(limit) = query.limit {
            shorten(&mut value, limit);
        }
        value
    }

    /// Put records of the world where a generated value links to an entity.
    fn link(
        &self,
        store: &Arc<EntityStore>,
        spec: &ValueSpec,
        value: &mut JsonValue,
        ordinal: u64,
        depth: usize,
    ) {
        match spec {
            ValueSpec::Relation(relation) => {
                let keys = store.keys(relation.target.as_str());
                let count = u64::try_from(keys.len()).unwrap_or(u64::MAX);
                let key = ordinal
                    .checked_rem(count)
                    .and_then(|at| keys.get(usize::try_from(at).ok()?));
                if depth > MAX_EXPAND_DEPTH {
                    if let Some(key) = key {
                        *value = self.brief(store, relation, &key.to_string(), depth);
                    }
                } else if let Some(record) =
                    key.and_then(|key| store.get(relation.target.as_str(), key))
                {
                    let entity = record.entity.clone();
                    *value = self.expand_with(store, entity.as_str(), record, depth);
                }
            }
            ValueSpec::List(inner) => {
                if let JsonValue::Array(items) = value {
                    for (at, item) in (ordinal..).zip(items) {
                        self.link(store, inner, item, at, depth);
                    }
                }
            }
            ValueSpec::Embedded(fields) => {
                let JsonValue::Object(object) = value else {
                    return;
                };
                for field in fields {
                    if let Some(held) = object.get_mut(field.name.as_str()) {
                        self.link(store, &field.value, held, ordinal, depth);
                    } else if field.relation().is_some() && field.required {
                        let mut held = match (field.value.is_list(), depth > MAX_EXPAND_DEPTH) {
                            (true, true) => JsonValue::Array(Vec::new()),
                            (true, false) => JsonValue::Array(vec![JsonValue::Null]),
                            (false, _) => JsonValue::Null,
                        };
                        self.link(store, &field.value, &mut held, ordinal, depth);
                        object.insert(field.name.to_string(), held);
                    }
                }
            }
            _ => {}
        }
    }

    /// Whether a server gives a record this field rather than its client.
    fn fills_in(&self, field: &str) -> bool {
        const NAMES: [&str; 10] = [
            "id", "status", "state", "url", "href", "self", "links", "etag", "version", "object",
        ];
        let store = self.world.store();
        let is_key = self
            .plan
            .entity()
            .and_then(|entity| store.graph().get(entity.as_str()))
            .is_some_and(|held| held.key.iter().any(|part| part.field == field));
        is_key
            || values::is_lifecycle_time(field)
            || NAMES
                .iter()
                .any(|name| field.trim_start_matches('_').eq_ignore_ascii_case(name))
            || field.ends_with("_count")
            || field.ends_with("Count")
    }

    /// Drop the records a lagging replica has not caught up to yet.
    ///
    /// Measured in writes rather than seconds, so two identical requests
    /// answer identically and a delta snapshot can carry it. What it buys is
    /// the client path that matters: a `POST` answers 201 with the record, the
    /// `GET` straight after does not list it, and a client that retries or
    /// polls gets it — which is exactly the code a read-your-writes bug lives
    /// in and the one a mock with no lag can never exercise.
    fn hold_back_the_lag(
        &self,
        store: &Arc<EntityStore>,
        entity: &LeanString,
        page: &mut crate::core::EntityPage,
    ) {
        let lag = self.behaviour.replica_lag as u64;
        if lag == 0 {
            return;
        }
        let now = store.writes();
        let definition = store.graph().get(entity.as_str());
        let extract_key = |record: &JsonValue| -> Option<EntityKey> {
            let fields = record.as_object()?;
            if let Some(def) = definition {
                if def.key.len() > 1 {
                    let mut parts = Vec::with_capacity(def.key.len());
                    for part in def.key.iter() {
                        let text = fields.get(part.field.as_str()).and_then(key_text)?;
                        parts.push(LeanString::from(text.as_str()));
                    }
                    return Some(EntityKey::from_parts(parts));
                }
                if let Some(field) = def.key.as_single() {
                    let text = fields.get(field.as_str()).and_then(key_text)?;
                    return Some(self.world.entity_key(entity.as_str(), &text));
                }
            }
            let text = fields.get("id").and_then(key_text)?;
            Some(self.world.entity_key(entity.as_str(), &text))
        };
        let visible = |record: &JsonValue| {
            extract_key(record)
                .and_then(|key| store.created_at(entity.as_str(), &key))
                .is_none_or(|at| now.saturating_sub(at) > lag)
        };
        let before = page.records.len();
        page.records.retain(visible);
        let dropped_on_page = before.saturating_sub(page.records.len());
        let total_hidden = store
            .lag_hidden_count(entity.as_str(), now, lag)
            .max(dropped_on_page);
        page.total = page.total.saturating_sub(total_hidden);
    }

    /// Where a created record is addressable.
    ///
    /// The collection path plus the key, which is what an item path under this
    /// operation's own path is — an operation that creates at `/folders`
    /// serves the thing it made at `/folders/{id}`.
    fn created_at(&self, key: &str) -> String {
        format!("{}/{key}", self.path.trim_end_matches('/'))
    }

    /// The answer to a write: the record, or what the document has instead, such
    /// as `{ "ok": true }`.
    fn done(&self, record: impl FnOnce() -> JsonValue) -> DynamicResponse {
        match &self.acknowledges {
            Some(Acknowledgement::Example(example)) => self.ok(example),
            Some(Acknowledgement::Shape(shape)) => self.ok(&self.invent(self.id.as_str(), shape)),
            None => self.ok(&record()),
        }
    }

    fn ok(&self, body: &JsonValue) -> DynamicResponse {
        DynamicResponse {
            status: Some(self.status),
            body: Bytes::from(body.to_string()),
            ..DynamicResponse::default()
        }
    }

    /// Nothing here — or, when the mount asked for soft deletes and the world
    /// remembers removing it, something that *was* here.
    ///
    /// The difference matters to a client: 404 says try again with a different
    /// key, 410 says stop asking.
    fn not_found(&self, entity: &str, key: &str) -> DynamicResponse {
        if self.behaviour.soft_delete
            && !key.is_empty()
            && self
                .world
                .store()
                .was_removed(entity, &self.world.entity_key(entity, key))
        {
            return self.failure(StatusCode::GONE, &format!("{entity} `{key}` was removed"));
        }
        self.failure(
            StatusCode::NOT_FOUND,
            &format!("no {entity} with key `{key}`"),
        )
    }

    /// The error that the document describes for this status: its example, or
    /// else one of its shape that says what went wrong.
    fn declared_failure(&self, status: StatusCode, message: &str) -> Option<JsonValue> {
        let operation = self.table.operations.get(self.operation_index)?;
        let schema = operation
            .response_for_status(status.as_u16())
            .filter(|held| !held.status.is_success_range())?
            .schema
            .as_ref()?;
        let node = self.table.schemas.effective(schema)?;
        if let Some(example) = node.examples.first() {
            return Some(example.clone());
        }
        if node.properties.is_empty() {
            return None;
        }
        let entities = FxHashSet::default();
        let lens = Lens {
            book: &self.table.schemas,
            entities: &entities,
            profile: &crate::profile::DefaultProfile,
        };
        let spec = answer_spec_of(&lens, schema, self.id.as_str());
        let seed = ValueSeed::new(self.world.seed(), self.id.as_str(), status.as_u16().into());
        let mut value = generate(&spec, self.id.as_str(), seed);
        explain(&mut value, status, message);
        Some(value)
    }

    /// A failure, in whichever shape this mount asked for.
    ///
    /// RFC 9457 when the mount said so, because a client with a generic
    /// problem-details reader gets a `title` and a `status` out of it and
    /// cannot get either out of an envelope invented per API. Otherwise the
    /// engine's own, which is deliberately generic for the same reason: an
    /// API's own error envelope is its own, and the way to serve that one is
    /// an ordinary mock at a higher priority.
    fn failure(&self, status: StatusCode, message: &str) -> DynamicResponse {
        if self.behaviour.problem_json {
            return DynamicResponse {
                status: Some(status),
                headers: Some(
                    std::iter::once((
                        "content-type".to_string(),
                        "application/problem+json".to_string(),
                    ))
                    .collect(),
                ),
                body: Bytes::from(super::protocol::problem(status, message).to_string()),
                ..DynamicResponse::default()
            };
        }
        let body = self.declared_failure(status, message).unwrap_or_else(|| {
            serde_json::json!({
                "error": { "status": status.as_u16(), "message": message }
            })
        });
        DynamicResponse {
            status: Some(status),
            body: Bytes::from(body.to_string()),
            ..DynamicResponse::default()
        }
    }
}

/// Put what went wrong where the error of an API has room for it.
fn explain(value: &mut JsonValue, status: StatusCode, message: &str) {
    const TEXTS: [&str; 5] = [
        "message",
        "detail",
        "error_description",
        "description",
        "title",
    ];
    const CODES: [&str; 3] = ["status", "status_code", "statusCode"];
    match value {
        JsonValue::Object(fields) => {
            for (name, held) in fields {
                let is =
                    |names: &[&str]| names.iter().any(|known| name.eq_ignore_ascii_case(known));
                match held {
                    JsonValue::String(text) if is(&TEXTS) => *text = message.to_string(),
                    JsonValue::Number(_) if is(&CODES) || is(&["code"]) => {
                        *held = status.as_u16().into();
                    }
                    held => explain(held, status, message),
                }
            }
        }
        JsonValue::Array(items) => {
            for item in items {
                explain(item, status, message);
            }
        }
        _ => {}
    }
}

/// The smallest honest object for a link the expansion stopped at: its key.
fn mini_representation(
    graph: &crate::core::world::model::EntityGraph,
    relation: &crate::core::world::model::Relation,
    key: &str,
) -> JsonValue {
    let target = graph.get(relation.target.as_str());
    let field = target
        .and_then(|entity| entity.key.as_single().cloned())
        .unwrap_or_else(|| LeanString::from("id"));
    let kind = target.and_then(key_kind_of).unwrap_or(ScalarKind::String);

    let mut object = JsonMap::new();
    object.insert(field.to_string(), values::key_json(&kind, key));
    JsonValue::Object(object)
}

/// The kind an entity's key field was declared as.
fn key_kind_of(entity: &EntityType) -> Option<ScalarKind> {
    let field = entity.key.as_single()?;
    match &entity.field(field.as_str())?.value {
        ValueSpec::Scalar(scalar) => Some(scalar.kind.clone()),
        _ => None,
    }
}

/// A key as text, however the payload wrote it.
fn key_text(value: &JsonValue) -> Option<String> {
    values::key_text(value)
}

fn concrete_or(entity: &LeanString, members: &[LeanString]) -> Vec<LeanString> {
    if members.is_empty() {
        vec![entity.clone()]
    } else {
        members.to_vec()
    }
}

fn key_of(entity: &EntityType, fields: &JsonMap<String, JsonValue>) -> Option<EntityKey> {
    let parts = entity
        .key
        .iter()
        .map(|part| match fields.get(part.field.as_str())? {
            JsonValue::String(value) => Some(LeanString::from(value.as_str())),
            other => Some(LeanString::from(other.to_string())),
        })
        .collect::<Option<Vec<_>>>()?;
    Some(EntityKey::from_parts(parts))
}

fn sort_key(field: &str) -> String {
    // `-name` and `name:desc` are both spellings people reach for; the world
    // takes the first, so the second is translated rather than rejected.
    match field.split_once(':') {
        Some((name, "desc" | "DESC")) => format!("-{name}"),
        Some((name, _)) => name.to_string(),
        None => field.to_string(),
    }
}

/// A query value read as the kind the field actually holds.
fn typed_value(value: &str, kind: &ScalarKind) -> JsonValue {
    match kind {
        ScalarKind::Int => value
            .parse::<i64>()
            .map_or_else(|_| JsonValue::String(value.to_string()), JsonValue::from),
        ScalarKind::Float => value
            .parse::<f64>()
            .ok()
            .and_then(serde_json::Number::from_f64)
            .map_or_else(|| JsonValue::String(value.to_string()), JsonValue::Number),
        ScalarKind::Boolean => match value {
            "true" | "1" => JsonValue::Bool(true),
            "false" | "0" => JsonValue::Bool(false),
            other => JsonValue::String(other.to_string()),
        },
        ScalarKind::String | ScalarKind::Id | ScalarKind::Custom(_) => {
            JsonValue::String(value.to_string())
        }
    }
}

/// Stable hash of a request body used to detect `Idempotency-Key` reuse with a
/// different payload. JSON objects are hashed in sorted-key canonical order so
/// whitespace and key-order differences do not falsely trigger mismatches.
fn canonical_body_hash(ctx: &RequestContext) -> u64 {
    use std::hash::{Hash as _, Hasher as _};
    let mut hasher = rustc_hash::FxHasher::default();
    if let Some(json) = &ctx.body_json {
        hash_canonical_json(json, &mut hasher);
        return hasher.finish();
    }
    if let Some(raw) = ctx.body.as_deref() {
        if let Ok(parsed) = serde_json::from_str::<JsonValue>(raw) {
            hash_canonical_json(&parsed, &mut hasher);
        } else {
            raw.hash(&mut hasher);
        }
    }
    hasher.finish()
}

fn hash_canonical_json(value: &JsonValue, hasher: &mut rustc_hash::FxHasher) {
    use std::hash::Hash as _;
    match value {
        JsonValue::Null => 0u8.hash(hasher),
        JsonValue::Bool(b) => {
            1u8.hash(hasher);
            b.hash(hasher);
        }
        JsonValue::Number(n) => {
            2u8.hash(hasher);
            n.to_string().hash(hasher);
        }
        JsonValue::String(s) => {
            3u8.hash(hasher);
            s.hash(hasher);
        }
        JsonValue::Array(items) => {
            4u8.hash(hasher);
            items.len().hash(hasher);
            for item in items {
                hash_canonical_json(item, hasher);
            }
        }
        JsonValue::Object(map) => {
            5u8.hash(hasher);
            map.len().hash(hasher);
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort_unstable();
            for key in keys {
                key.hash(hasher);
                if let Some(val) = map.get(key) {
                    hash_canonical_json(val, hasher);
                }
            }
        }
    }
}

/// A stable ordinal for a request path, so an unclassified operation answers
/// the same way for the same path and differently for a different one.
fn path_ordinal(path: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = rustc_hash::FxHasher::default();
    path.hash(&mut hasher);
    hasher.finish()
}

/// Whether an entity's field is worth offering as a filter.
///
/// A foreign key is compared against a stored key, so it is read as the kind
/// the *target's* key was declared as — filtering `?user_id=5` against a world
/// holding `5` and one holding `"5"` are different questions, and only the
/// schema knows which was asked.
#[must_use]
pub fn filterable_fields(
    entity: &EntityType,
    graph: &crate::core::world::model::EntityGraph,
) -> Vec<(LeanString, ScalarKind)> {
    entity
        .fields
        .iter()
        .filter_map(|field| match &field.value {
            ValueSpec::Scalar(scalar) => Some((field.name.clone(), scalar.kind.clone())),
            ValueSpec::Enum(_) => Some((field.name.clone(), ScalarKind::String)),
            ValueSpec::Relation(relation) => {
                // A link whose key is carried by a sibling is filterable
                // through that sibling, which is a scalar field in its own
                // right; offering the object's name as well would invite a
                // filter that can never match.
                if !relation.carrier.is_inline_key(&field.name) {
                    return None;
                }
                let kind = graph
                    .get(relation.target.as_str())
                    .and_then(key_kind_of)
                    .unwrap_or(ScalarKind::String);
                Some((field.name.clone(), kind))
            }
            _ => None,
        })
        .collect()
}
