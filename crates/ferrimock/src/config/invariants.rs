//! Declarative `invariants:` YAML AST for formal verification of mock
//! state machines, REST routes, and MCP tool workflows.
//!
//! Zero external dependencies beyond `serde` and `lean_string` (plus optional
//! `schemars` when the `schema` feature is enabled).

use lean_string::LeanString;
use serde::{Deserialize, Serialize};

/// Severity of an invariant violation.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum InvariantSeverity {
    #[default]
    Error,
    Warning,
}

impl InvariantSeverity {
    #[must_use]
    #[allow(clippy::trivially_copy_pass_by_ref)]
    pub const fn is_error(&self) -> bool {
        matches!(self, Self::Error)
    }
}

/// Scope over which an invariant is tracked (default / single key / composite keys).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(untagged)]
pub enum InvariantScope {
    /// Single scope key (e.g. `"order_id"` or `"session"`).
    Key(#[cfg_attr(feature = "schema", schemars(with = "String"))] LeanString),
    /// Composite scope keys (e.g. `["origin", "path"]`).
    Keys(#[cfg_attr(feature = "schema", schemars(with = "Vec<String>"))] Vec<LeanString>),
    /// Default scope (inferred from machine key or global).
    #[default]
    Default,
}

impl InvariantScope {
    #[must_use]
    pub const fn is_default(&self) -> bool {
        matches!(self, Self::Default)
    }
}

/// Precedence constraint: `before` must occur before `target` (optionally within `within`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct PrecedesRule {
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub before: LeanString,
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub target: LeanString,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
    pub within: Option<LeanString>,
}

/// Liveness constraint: once `trigger` holds, `target` must eventually occur
/// (optionally within a bounded `within` window).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct EventuallyRule {
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub trigger: LeanString,
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub target: LeanString,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
    pub within: Option<LeanString>,
}

/// Temporal cool-down constraint: forbid `event` until `elapsed` has passed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct ForbidUntilRule {
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub elapsed: LeanString,
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub event: LeanString,
}

/// A single declarative invariant attached to a mock collection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct InvariantConfig {
    /// Unique identifier for diagnostics and reports.
    #[cfg_attr(feature = "schema", schemars(with = "String"))]
    pub id: LeanString,

    /// Optional human-readable explanation of the invariant.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
    pub description: Option<LeanString>,

    /// Violation severity (`error` by default, or `warning`).
    #[serde(default, skip_serializing_if = "InvariantSeverity::is_error")]
    pub severity: InvariantSeverity,

    /// Optional target state machine name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
    pub machine: Option<LeanString>,

    /// Optional route pattern (e.g. `"POST /api/orders/:id/refund"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
    pub on: Option<LeanString>,

    /// Whether this invariant applies to MCP traffic.
    #[serde(default, skip_serializing_if = "is_false")]
    pub mcp: bool,

    /// Tracking scope (default, single key, or composite keys like `["origin", "path"]`).
    #[serde(default, skip_serializing_if = "InvariantScope::is_default")]
    pub scope: InvariantScope,

    /// Forbidden state/transition predicate (e.g. `"state == 'cancelled' after state == 'shipped'"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
    pub never: Option<LeanString>,

    /// Tera-style boolean invariant that must always hold.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
    pub always: Option<LeanString>,

    /// Event/state ordering constraint (`before` must precede `target`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub precedes: Option<PrecedesRule>,

    /// Liveness constraint (`trigger` must eventually lead to `target`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub eventually: Option<EventuallyRule>,

    /// Declared terminal states for deadlock-freedom checks.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[cfg_attr(feature = "schema", schemars(with = "Vec<String>"))]
    pub terminal: Vec<LeanString>,

    /// Anchor event/state for temporal constraints such as `forbid_until`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(with = "Option<String>"))]
    pub after: Option<LeanString>,

    /// Forbid an event until `elapsed` has passed after `after`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub forbid_until: Option<ForbidUntilRule>,
}

#[allow(clippy::trivially_copy_pass_by_ref)]
const fn is_false(b: &bool) -> bool {
    !*b
}
