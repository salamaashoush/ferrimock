//! Expanding a `serve:` mock into the routes that serve the world.
//!
//! A `serve:` entry is a *family* of mocks written as one. GraphQL makes a
//! family of one — the endpoint, matching any operation, because a schema
//! cannot know the operation names a client will choose. A protocol that
//! designs many endpoints expands to one mock per operation instead, so
//! coverage names the endpoints and a hand-written mock overrides exactly one
//! of them.

use std::sync::Arc;

use crate::core::World;
use crate::types::MockDefinition;

/// How strictly an OpenAPI-backed REST mount validates traffic against its
/// specification.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize,
)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "lowercase")]
pub enum ValidationMode {
    /// No contract validation.
    Off,
    /// Reject invalid requests (`400`) and invalid responses (`500`) with
    /// RFC 9457 `application/problem+json`.
    Strict,
    /// Pass traffic through, attach `X-Ferrimock-Contract-Warnings`, and
    /// record violations for inspection.
    Warn,
    /// Reject invalid requests (`400`); do not validate responses (default).
    ///
    /// The default, because a client that sends what the real API refuses
    /// should find out from the mock.
    #[default]
    Request,
    /// Reject invalid responses (`500`); do not validate requests.
    Response,
}

impl ValidationMode {
    /// Whether validation is completely disabled.
    #[must_use]
    pub const fn is_off(self) -> bool {
        matches!(self, Self::Off)
    }

    /// Whether incoming requests are validated.
    #[must_use]
    pub const fn validates_request(self) -> bool {
        matches!(self, Self::Strict | Self::Warn | Self::Request)
    }

    /// Whether outgoing responses are validated.
    #[must_use]
    pub const fn validates_response(self) -> bool {
        matches!(self, Self::Strict | Self::Warn | Self::Response)
    }

    /// Whether invalid requests are rejected with `400`.
    #[must_use]
    pub const fn rejects_request(self) -> bool {
        matches!(self, Self::Strict | Self::Request)
    }

    /// Whether invalid responses are rejected with `500`.
    #[must_use]
    pub const fn rejects_response(self) -> bool {
        matches!(self, Self::Strict | Self::Response)
    }

    /// Whether violations are surfaced as warning headers instead of errors.
    #[must_use]
    pub const fn is_warn(self) -> bool {
        matches!(self, Self::Warn)
    }
}

/// What a mount asked the serve layer to do beyond answering.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(default)]
pub struct Behaviour {
    /// `ETag` on a single record, `If-None-Match` answering 304, `If-Match`
    /// answering 412.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub conditional: bool,
    /// A removed record answers 410 rather than 404, which is the difference
    /// between "there is nothing here" and "there was, and it is gone".
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub soft_delete: bool,
    /// Errors as `application/problem+json` (RFC 9457) rather than as this
    /// engine's own envelope.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub problem_json: bool,
    /// How many further writes a created record stays invisible to a list for.
    ///
    /// Counted in *writes*, not seconds. Wall-clock lag would make `keys()`,
    /// `count()` and every page total functions of the clock — two identical
    /// requests answering differently — and a delta snapshot has nowhere to
    /// keep a timer, so a rebuild would restart every one of them and could
    /// resurrect records that had already become visible.
    #[serde(skip_serializing_if = "is_zero")]
    pub replica_lag: usize,
    /// Replay the answer an `Idempotency-Key` already got rather than acting
    /// on the request twice.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub idempotency: bool,
    /// OpenAPI contract validation mode (`off`, `strict`, `warn`, `request`, `response`).
    #[serde(skip_serializing_if = "is_usual")]
    pub validate: ValidationMode,
}

#[allow(clippy::trivially_copy_pass_by_ref, reason = "serde asks for it")]
fn is_zero(number: &usize) -> bool {
    *number == 0
}

#[allow(clippy::trivially_copy_pass_by_ref, reason = "serde asks for it")]
fn is_usual(mode: &ValidationMode) -> bool {
    *mode == ValidationMode::default()
}

impl Behaviour {
    /// Nothing beyond answering. What replay gets, whatever the mount asked
    /// for.
    #[must_use]
    pub const fn none() -> Self {
        Self {
            conditional: false,
            soft_delete: false,
            problem_json: false,
            replica_lag: 0,
            idempotency: false,
            validate: ValidationMode::Off,
        }
    }

    #[must_use]
    pub const fn is_none(&self) -> bool {
        !self.conditional
            && !self.soft_delete
            && !self.problem_json
            && self.replica_lag == 0
            && !self.idempotency
            && self.validate.is_off()
    }
}

/// Something that can be done to a type.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "lowercase")]
pub enum Does {
    List,
    Get,
    Create,
    Update,
    Replace,
    Delete,
}

impl Does {
    pub const ALL: [Self; 6] = [
        Self::List,
        Self::Get,
        Self::Create,
        Self::Update,
        Self::Replace,
        Self::Delete,
    ];

    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::List => "list",
            Self::Get => "get",
            Self::Create => "create",
            Self::Update => "update",
            Self::Replace => "replace",
            Self::Delete => "delete",
        }
    }

    pub const fn method(self) -> &'static str {
        match self {
            Self::List | Self::Get => "GET",
            Self::Create => "POST",
            Self::Update => "PATCH",
            Self::Replace => "PUT",
            Self::Delete => "DELETE",
        }
    }

    /// Whether it is about one that there is.
    #[must_use]
    pub const fn is_of_one(self) -> bool {
        !matches!(self, Self::List | Self::Create)
    }
}

/// One of them, where it is not as usual.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(default)]
pub struct OperationOptions {
    /// What comes back, as a field is written: `{ data: "Order[]" }`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub answer: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    /// What can be in the query. All fields can, where nothing is said.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub query: Option<serde_json::Map<String, serde_json::Value>>,
    /// What a client sends, where the record is in a field of it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
    /// Whether a `PUT` keeps what it is not sent.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub merges: bool,
}

/// Something that a client does to one record and that is no change it writes
/// itself, such as `POST /orders/7/pay`.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(default)]
pub struct ActionOptions {
    /// What it changes: `{ status: paid }`. Nothing has to be said where the
    /// action is an event of `states`, which says where it leads.
    #[serde(skip_serializing_if = "serde_json::Map::is_empty")]
    #[cfg_attr(
        feature = "schema",
        schemars(with = "std::collections::BTreeMap<String, serde_json::Value>")
    )]
    pub set: serde_json::Map<String, serde_json::Value>,
    /// What comes back: the record, unless this says otherwise.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub answer: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<u16>,
    /// `POST`, unless this says otherwise.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub method: Option<String>,
}

/// Actions by their name, which is the last part of their path.
///
/// They are a list where there is nothing more to say of them: `[pay, ship]`.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
pub struct Actions(pub std::collections::BTreeMap<String, ActionOptions>);

impl Actions {
    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl<'de> serde::Deserialize<'de> for Actions {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Reader;

        impl<'de> serde::de::Visitor<'de> for Reader {
            type Value = Actions;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("actions by their name, or a list of names")
            }

            fn visit_seq<A: serde::de::SeqAccess<'de>>(
                self,
                mut list: A,
            ) -> Result<Actions, A::Error> {
                let mut actions = Actions::default();
                while let Some(name) = list.next_element()? {
                    actions.0.insert(name, ActionOptions::default());
                }
                Ok(actions)
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<Actions, A::Error> {
                let mut actions = Actions::default();
                while let Some((name, options)) = map.next_entry::<_, Option<ActionOptions>>()? {
                    actions.0.insert(name, options.unwrap_or_default());
                }
                Ok(actions)
            }
        }

        deserializer.deserialize_any(Reader)
    }
}

#[cfg(feature = "schema")]
impl schemars::JsonSchema for Actions {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "Actions".into()
    }

    fn json_schema(generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
        let one = generator.subschema_for::<Option<ActionOptions>>();
        schemars::json_schema!({
            "anyOf": [
                { "type": "array", "items": { "type": "string" } },
                { "type": "object", "additionalProperties": one },
            ],
        })
    }
}

/// Where the records of a type are, and what is around them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RouteOptions {
    /// What can be done. Everything, where nothing is said.
    pub only: Option<Vec<Does>>,
    /// The field that a path has of a record, where that is not its key.
    pub by: Option<String>,
    /// The key of the one record that this is about, as `/me` is.
    pub record: Option<serde_json::Value>,
    pub actions: Actions,
    pub list: OperationOptions,
    pub get: OperationOptions,
    pub create: OperationOptions,
    pub update: OperationOptions,
    pub replace: OperationOptions,
    pub delete: OperationOptions,
    /// How errors look, by status.
    pub errors: std::collections::BTreeMap<String, serde_json::Value>,
}

impl RouteOptions {
    #[cfg(all(feature = "spec", feature = "consolidator"))]
    pub(crate) const fn of_mut(&mut self, does: Does) -> &mut OperationOptions {
        match does {
            Does::List => &mut self.list,
            Does::Get => &mut self.get,
            Does::Create => &mut self.create,
            Does::Update => &mut self.update,
            Does::Replace => &mut self.replace,
            Does::Delete => &mut self.delete,
        }
    }

    #[cfg(feature = "spec")]
    pub(crate) const fn of(&self, does: Does) -> &OperationOptions {
        match does {
            Does::List => &self.list,
            Does::Get => &self.get,
            Does::Create => &self.create,
            Does::Update => &self.update,
            Does::Replace => &self.replace,
            Does::Delete => &self.delete,
        }
    }
}

impl OperationOptions {
    pub(super) fn is_usual(&self) -> bool {
        *self == Self::default()
    }
}

/// What a `serve:` mock serves, and where.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ServeConfig {
    /// `rest`, `graphql`, `mcp`, `uploads`, or one of the `types` of the world.
    pub what: String,
    /// The path or URL that it is at.
    pub at: String,
    /// The schema, where the world has more than one for the protocol.
    pub schema: Option<String>,
    /// What a real server does that a schema does not say.
    pub behaviour: Behaviour,
    pub mcp: Option<Box<super::mcp::McpServeOptions>>,
    #[cfg(feature = "uploads")]
    pub uploads: Option<Box<crate::storage::UploadsConfig>>,
    pub routes: RouteOptions,
}

/// Protocols `serve:` understands, for the error when it does not.
#[cfg(feature = "spec")]
pub(crate) const KNOWN_PROTOCOLS: [&str; 4] = ["graphql", "rest", "mcp", "uploads"];

/// Priority a schema-derived route takes.
///
/// Below the default 100, so a mock written by hand outranks the backend
/// without anyone having to think about numbers.
pub const SERVED_PRIORITY: u32 = 50;

/// Expand one `serve:` mock.
///
/// The definition arrives fully lowered — URL, priority, scope, headers, delay
/// — because those are the mock's business, not the schema's.
pub fn expand(
    mock: MockDefinition,
    serve: &ServeConfig,
    world: &Arc<World>,
) -> crate::Result<Vec<MockDefinition>> {
    expand_with_context(
        mock,
        serve,
        Some(world),
        #[cfg(feature = "mcp")]
        None,
        None,
    )
}

/// Expand one `serve:` mock with optional entity world, MCP session store, and
/// template runtime.
pub fn expand_with_context(
    mock: MockDefinition,
    serve: &ServeConfig,
    world: Option<&Arc<World>>,
    #[cfg(feature = "mcp")] mcp_sessions: Option<&Arc<crate::mcp::McpSessionStore>>,
    template_runtime: Option<&crate::template::TemplateRuntime>,
) -> crate::Result<Vec<MockDefinition>> {
    match serve.what.as_str() {
        "graphql" => {
            let world = world.ok_or_else(|| {
                crate::mp_err!(
                    "mock `{}`: `serve: graphql` needs the entity world, which only the \
                     registry's loader supplies",
                    mock.id
                )
            })?;
            expand_graphql(mock, serve, world)
        }
        "rest" => {
            let world = world.ok_or_else(|| {
                crate::mp_err!(
                    "mock `{}`: `serve: rest` needs the entity world, which only the \
                     registry's loader supplies",
                    mock.id
                )
            })?;
            expand_rest(&mock, serve, world)
        }
        "mcp" => {
            #[cfg(feature = "mcp")]
            {
                expand_mcp(mock, serve, world, mcp_sessions, template_runtime)
            }
            #[cfg(not(feature = "mcp"))]
            {
                let _ = template_runtime;
                Err(crate::mp_err!(
                    "mock `{}`: `serve: mcp` requires the `mcp` feature",
                    mock.id
                ))
            }
        }
        #[cfg(feature = "uploads")]
        "uploads" => {
            let world = world.ok_or_else(|| {
                crate::mp_err!("mock `{}`: `serve: uploads` needs the world", mock.id)
            })?;
            let config = serve.uploads.as_deref().cloned().unwrap_or_default();
            crate::storage::mount(mock, &serve.at, &config, world)
        }
        name => {
            let world = world.ok_or_else(|| {
                crate::mp_err!("mock `{}`: `serve: {name}` needs the entity world", mock.id)
            })?;
            expand_type(&mock, serve, world)
        }
    }
}

#[cfg(feature = "mcp")]
fn expand_mcp(
    mock: MockDefinition,
    serve: &ServeConfig,
    world: Option<&Arc<World>>,
    mcp_sessions: Option<&Arc<crate::mcp::McpSessionStore>>,
    template_runtime: Option<&crate::template::TemplateRuntime>,
) -> crate::Result<Vec<MockDefinition>> {
    if !mock.request.methods.is_empty() {
        return Err(crate::mp_err!(
            "mock `{}`: `serve: mcp` mounts POST, GET, and DELETE on the MCP endpoint, \
             so it takes no `match`.",
            mock.id
        ));
    }

    let owned_store;
    let sessions = if let Some(store) = mcp_sessions {
        store
    } else {
        owned_store = Arc::new(crate::mcp::McpSessionStore::new());
        &owned_store
    };

    let has_inline_capabilities = serve.mcp.as_deref().is_some_and(|opts| {
        !opts.tools.is_empty()
            || !opts.resources.is_empty()
            || !opts.resource_templates.is_empty()
            || !opts.prompts.is_empty()
    });

    #[cfg(feature = "spec")]
    let should_use_schema = serve.schema.as_deref().is_some()
        || (!has_inline_capabilities
            && world.is_some_and(|w| w.schemas().iter().any(|s| s.binding.protocol() == "mcp")));

    #[cfg(not(feature = "spec"))]
    let should_use_schema = serve.schema.as_deref().is_some();

    if should_use_schema {
        #[cfg(feature = "spec")]
        {
            let world = world.ok_or_else(|| {
                crate::mp_err!(
                    "mock `{}`: schema-backed `serve: mcp` needs the entity world, which only \
                     the registry's loader supplies",
                    mock.id
                )
            })?;
            return expand_mcp_schema(mock, serve, world, sessions);
        }
        #[cfg(not(feature = "spec"))]
        {
            let _ = (world, has_inline_capabilities);
            return Err(crate::mp_err!(
                "mock `{}`: schema-backed `serve: mcp` requires the `spec` feature",
                mock.id
            ));
        }
    }

    let default_opts = super::mcp::McpServeOptions::default();
    let opts = serve.mcp.as_deref().unwrap_or(&default_opts);
    crate::mcp::http::expand_inline_mcp(mock, opts, serve.behaviour, sessions, template_runtime)
}

#[cfg(all(feature = "mcp", feature = "spec"))]
fn expand_mcp_schema(
    mock: MockDefinition,
    serve: &ServeConfig,
    world: &Arc<World>,
    sessions: &Arc<crate::mcp::McpSessionStore>,
) -> crate::Result<Vec<MockDefinition>> {
    use crate::core::world::Binding;
    use crate::spec::bind::mcp::McpBackend;

    let schema = world.resolve_schema("mcp", serve.schema.as_deref(), mock.id.as_str())?;
    let backend = match &schema.binding {
        Binding::Mcp(manifest) => McpBackend::build(manifest, world, serve.behaviour),
        Binding::OpenApi(table) => McpBackend::from_openapi(table, world, serve.behaviour),
        Binding::GraphQL(_) => {
            return Err(crate::mp_err!(
                "mock `{}`: {} is neither an MCP manifest nor an OpenAPI document",
                mock.id,
                schema.path.display()
            ));
        }
    };

    crate::spec::emit::bind_mcp(mock, &backend, serve.mcp.as_deref(), sessions)
}

#[cfg(feature = "spec")]
fn expand_graphql(
    mut mock: MockDefinition,
    serve: &ServeConfig,
    world: &Arc<World>,
) -> crate::Result<Vec<MockDefinition>> {
    use crate::core::world::Binding;
    use crate::spec::bind::graphql::GraphQLBackend;

    let schema = world.resolve_schema("graphql", serve.schema.as_deref(), mock.id.as_str())?;
    let Binding::GraphQL(parsed) = &schema.binding else {
        return Err(crate::mp_err!(
            "mock `{}`: {} is not a GraphQL schema",
            mock.id,
            schema.path.display()
        ));
    };

    // One backend per mount. Two mounts of the same schema build two
    // executable schemas over one world, so they serve identical data — which
    // is what sharing the world means, and cheaper to keep than to cache.
    let backend = Arc::new(
        GraphQLBackend::build(parsed, Arc::clone(world)).map_err(|e| {
            crate::mp_err!(
                "mock `{}`: could not build an executable schema from {}: {e}",
                mock.id,
                schema.path.display()
            )
        })?,
    );

    // `source_file` stays whatever the caller set: the mock is declared in a
    // collection, and that is the file `reload_file` knows how to re-run.
    // Pointing it at the schema would make a reload try to rebuild routes from
    // a file that declares no routes, and they would silently disappear.
    crate::spec::emit::bind_graphql(&mut mock, backend);
    Ok(vec![mock])
}

/// Expand a `serve: rest` mock into one mock per operation.
///
/// The document says method and path; the mock says the base URL, the host,
/// the priority and everything else. Neither can supply the other's half —
/// which is why a document is loaded into the world and mounted by a mock,
/// rather than being a route source of its own.
#[cfg(feature = "spec")]
fn expand_rest(
    mock: &MockDefinition,
    serve: &ServeConfig,
    world: &Arc<World>,
) -> crate::Result<Vec<MockDefinition>> {
    use crate::core::world::Binding;
    use crate::spec::bind::rest::RestBackend;

    // Operations carry their own methods, so a method on the mount would have
    // to either contradict them or be ignored. Saying so beats both.
    if !mock.request.methods.is_empty() {
        return Err(crate::mp_err!(
            "mock `{}`: `serve: rest` mounts every operation at its own method, so \
             it takes no `match`, which names `{}`.",
            mock.id,
            mock.request
                .methods
                .first()
                .map_or_else(String::new, |method| method.as_str().to_string())
        ));
    }

    let schema = world.resolve_schema("rest", serve.schema.as_deref(), mock.id.as_str())?;
    let Binding::OpenApi(table) = &schema.binding else {
        return Err(crate::mp_err!(
            "mock `{}`: {} is not an OpenAPI document",
            mock.id,
            schema.path.display()
        ));
    };

    let backend = RestBackend::build_with(
        table,
        world,
        &crate::profile::DefaultProfile,
        serve.behaviour,
    );
    // `source_file` stays whatever the caller set, for the same reason it does
    // under `serve: graphql`: the mocks are declared in a collection, and that
    // is the file `reload_file` knows how to re-run.
    crate::spec::emit::bind_rest(mock, &backend)
}

/// Expand `serve: Order` into a mock for each thing that can be done to one.
#[cfg(feature = "spec")]
fn expand_type(
    mock: &MockDefinition,
    serve: &ServeConfig,
    world: &Arc<World>,
) -> crate::Result<Vec<MockDefinition>> {
    let path = crate::types::UrlPattern::split_absolute_url(&serve.at)
        .map_or(serve.at.as_str(), |(_, path)| path);
    let backend = world.backend_for(&serve.what, path, &serve.routes, serve.behaviour);
    let backend = backend.map_err(|error| crate::mp_err!("mock `{}`: {error}", mock.id))?;
    // The routes have all of the path, with the parameters that are in it.
    let mut mock = mock.clone();
    mock.request.url_patterns = smallvec::SmallVec::new();
    crate::spec::emit::bind_rest(&mock, &backend)
}

#[cfg(not(feature = "spec"))]
fn expand_type(
    mock: &MockDefinition,
    serve: &ServeConfig,
    _world: &Arc<World>,
) -> crate::Result<Vec<MockDefinition>> {
    Err(crate::mp_err!(
        "mock `{}`: serving `{}` needs the `spec` feature",
        mock.id,
        serve.what
    ))
}

#[cfg(not(feature = "spec"))]
#[allow(clippy::needless_pass_by_value)]
fn expand_graphql(
    mock: MockDefinition,
    _serve: &ServeConfig,
    _world: &Arc<World>,
) -> crate::Result<Vec<MockDefinition>> {
    Err(crate::mp_err!(
        "mock `{}`: serving a schema needs the `spec` feature",
        mock.id
    ))
}

#[cfg(not(feature = "spec"))]
fn expand_rest(
    mock: &MockDefinition,
    _serve: &ServeConfig,
    _world: &Arc<World>,
) -> crate::Result<Vec<MockDefinition>> {
    Err(crate::mp_err!(
        "mock `{}`: serving a document needs the `spec` feature",
        mock.id
    ))
}

/// The priority a `serve:` mock takes when its config did not name one.
///
/// A schema-derived route sits below the default so a mock written by hand
/// outranks it without anyone doing arithmetic. A config that spells out the
/// default priority is read as not having chosen — the alternative is making
/// `priority` optional across the whole format for one case that does not
/// arise.
#[must_use]
pub fn priority_for(configured: u32) -> u32 {
    if configured == super::parser::DEFAULT_PRIORITY {
        SERVED_PRIORITY
    } else {
        configured
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    #[test]
    fn a_default_priority_drops_below_hand_written_mocks() {
        assert_eq!(
            priority_for(super::super::parser::DEFAULT_PRIORITY),
            SERVED_PRIORITY
        );
    }

    #[test]
    fn an_explicit_priority_is_kept() {
        assert_eq!(priority_for(250), 250);
    }

    #[test]
    fn an_unknown_protocol_names_the_known_ones() {
        let world = Arc::new(World::new());
        let mock = crate::config::MockConfig {
            id: "x".into(),
            serve: Some(Box::new(ServeConfig {
                what: "soap".to_string(),
                at: "/graphql".to_string(),
                ..ServeConfig::default()
            })),
            ..crate::config::MockConfig::default()
        };
        let collection = crate::config::MockCollectionConfig {
            mocks: vec![mock],
            ..crate::config::MockCollectionConfig::default()
        };
        let error = futures_executor::block_on(collection.into_mock_definitions_in(
            None,
            None,
            Some(&world),
        ))
        .unwrap_err()
        .to_string();
        assert!(error.contains("soap"), "unexpected: {error}");
        assert!(error.contains("graphql"), "unexpected: {error}");
    }
}
