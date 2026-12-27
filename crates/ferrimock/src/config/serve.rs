//! Expanding a `serve:` mock into the routes that serve the world.
//!
//! A `serve:` entry is a *family* of mocks written as one. GraphQL makes a
//! family of one — the endpoint, matching any operation, because a schema
//! cannot know the operation names a client will choose. A protocol that
//! designs many endpoints expands to one mock per operation instead, so
//! coverage names the endpoints and a hand-written mock overrides exactly one
//! of them.

use std::sync::Arc;

use super::parser::ServeConfig;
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
#[serde(default, deny_unknown_fields)]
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

/// Protocols `serve:` understands, for the error when it does not.
const KNOWN_PROTOCOLS: [&str; 3] = ["graphql", "rest", "mcp"];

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
    match serve.protocol() {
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
        "rest" | "openapi" => {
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
        other => Err(crate::mp_err!(
            "mock `{}`: `{other}` is not a protocol `serve:` understands (known: {})",
            mock.id,
            KNOWN_PROTOCOLS.join(", ")
        )),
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
             so `match` must not pin an HTTP method. Write `url:` instead.",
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

    let has_inline_capabilities = serve.mcp().is_some_and(|opts| {
        !opts.tools.is_empty()
            || !opts.resources.is_empty()
            || !opts.resource_templates.is_empty()
            || !opts.prompts.is_empty()
    });

    #[cfg(feature = "spec")]
    let should_use_schema = serve.schema().is_some()
        || (!has_inline_capabilities
            && world.is_some_and(|w| w.schemas().iter().any(|s| s.binding.protocol() == "mcp")));

    #[cfg(not(feature = "spec"))]
    let should_use_schema = serve.schema().is_some();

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
    let opts = serve.mcp().unwrap_or(&default_opts);
    crate::mcp::http::expand_inline_mcp(mock, opts, serve.behaviour(), sessions, template_runtime)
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

    let schema = world.resolve_schema("mcp", serve.schema(), mock.id.as_str())?;
    let backend = match &schema.binding {
        Binding::Mcp(manifest) => McpBackend::build(manifest, world, serve.behaviour()),
        Binding::OpenApi(table) => McpBackend::from_openapi(table, world, serve.behaviour()),
        Binding::GraphQL(_) => {
            return Err(crate::mp_err!(
                "mock `{}`: {} is neither an MCP manifest nor an OpenAPI document",
                mock.id,
                schema.path.display()
            ));
        }
    };

    crate::spec::emit::bind_mcp(mock, &backend, serve.mcp(), sessions)
}

#[cfg(feature = "spec")]
fn expand_graphql(
    mut mock: MockDefinition,
    serve: &ServeConfig,
    world: &Arc<World>,
) -> crate::Result<Vec<MockDefinition>> {
    use crate::core::world::Binding;
    use crate::spec::bind::graphql::GraphQLBackend;

    let schema = world.resolve_schema("graphql", serve.schema(), mock.id.as_str())?;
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
             `match` must not name one. Write `url:` rather than `{}:`.",
            mock.id,
            mock.request
                .methods
                .first()
                .map_or_else(String::new, |method| method.as_str().to_string())
        ));
    }

    let schema = world.resolve_schema("rest", serve.schema(), mock.id.as_str())?;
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
        serve.behaviour(),
    );
    // `source_file` stays whatever the caller set, for the same reason it does
    // under `serve: graphql`: the mocks are declared in a collection, and that
    // is the file `reload_file` knows how to re-run.
    crate::spec::emit::bind_rest(mock, &backend)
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
            match_config: Some(crate::config::MatchConfig {
                url: Some("/graphql".to_string()),
                ..crate::config::MatchConfig::default()
            }),
            ..crate::config::MockConfig::default()
        };
        let error = expand(
            futures_executor::block_on(mock.into_mock_definition_with_dir(None)).unwrap(),
            &ServeConfig::Protocol("soap".to_string()),
            &world,
        )
        .unwrap_err()
        .to_string();
        assert!(error.contains("soap"), "unexpected: {error}");
        assert!(error.contains("graphql"), "unexpected: {error}");
    }
}
