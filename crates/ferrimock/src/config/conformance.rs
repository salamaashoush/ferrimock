//! `conformance:` binds a machine to the API that is supposed to follow it.
//!
//! Only `ferrimock check conform` and `check learn` read it; serving mocks does
//! not. What is left out is inferred from the mocks that drive the machine or
//! from an OpenAPI document.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// How to start, drive and look at one instance of a machine on a real server.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct ConformanceConfig {
    /// Starts a fresh instance in the machine's initial state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub create: Option<BoundRequest>,
    /// Reads an instance; `state:` says where its state is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observe: Option<BoundRequest>,
    /// The request that fires each event.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub events: BTreeMap<String, BoundRequest>,
    /// Removes an instance once a test is done with it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delete: Option<BoundRequest>,
    /// Statuses that mean "not in this state". Any 4xx when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub refusal: Vec<u16>,
    /// How long an accepted event may take to show, for APIs that apply it later.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settle: Option<String>,
    /// Moves the server's clock by `{ms}`, which makes `after:` timers testable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clock: Option<BoundRequest>,
    /// Relations between values that have to hold across requests.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rules: Vec<DataRule>,
}

/// One request, written as `POST: /orders/{id}/pay`.
///
/// `{id}` is the instance, `{uuid}` a fresh identifier, and `{ms}` the wait
/// asked of `clock:`. They work in the path, in headers and in JSON strings.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct BoundRequest {
    #[serde(rename = "GET", default, skip_serializing_if = "Option::is_none")]
    pub get: Option<String>,
    #[serde(rename = "POST", default, skip_serializing_if = "Option::is_none")]
    pub post: Option<String>,
    #[serde(rename = "PUT", default, skip_serializing_if = "Option::is_none")]
    pub put: Option<String>,
    #[serde(rename = "PATCH", default, skip_serializing_if = "Option::is_none")]
    pub patch: Option<String>,
    #[serde(rename = "DELETE", default, skip_serializing_if = "Option::is_none")]
    pub delete: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "schema", schemars(with = "Option<serde_json::Value>"))]
    pub json: Option<Value>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    /// `create:` only. Where the response holds the instance's identifier.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// `observe:` only. Where the response holds the state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    /// `observe:` only. What the server calls a state of the machine, when that
    /// is not its own name.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub states: BTreeMap<String, StateNames>,
    /// `events:` only. Other bodies to try, merged into `json`. The server may
    /// refuse them; `rules:` judge the ones it accepts.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[cfg_attr(feature = "schema", schemars(with = "Vec<serde_json::Value>"))]
    pub vary: Vec<Value>,
}

/// One name or several.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(untagged)]
pub enum StateNames {
    One(String),
    Any(Vec<String>),
}

impl StateNames {
    #[must_use]
    pub fn as_slice(&self) -> &[String] {
        match self {
            Self::One(name) => std::slice::from_ref(name),
            Self::Any(names) => names,
        }
    }
}

impl BoundRequest {
    #[must_use]
    pub fn new(method: &str, path: impl Into<String>) -> Option<Self> {
        let mut request = Self::default();
        let slot = match method {
            "GET" => &mut request.get,
            "POST" => &mut request.post,
            "PUT" => &mut request.put,
            "PATCH" => &mut request.patch,
            "DELETE" => &mut request.delete,
            _ => return None,
        };
        *slot = Some(path.into());
        Some(request)
    }

    /// The one method and path it names, or `None` when there is not exactly one.
    #[must_use]
    pub fn target(&self) -> Option<(&'static str, &str)> {
        let mut named = [
            ("GET", &self.get),
            ("POST", &self.post),
            ("PUT", &self.put),
            ("PATCH", &self.patch),
            ("DELETE", &self.delete),
        ]
        .into_iter()
        .filter_map(|(method, path)| Some((method, path.as_deref()?)));
        let target = named.next()?;
        named.next().is_none().then_some(target)
    }
}

/// A Tera expression over what the test saw.
///
/// In scope: `created` (the body that created the instance), `request` and
/// `response` (the event's), `before` and `after` (the instance around it),
/// `event` and `state`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct DataRule {
    pub id: String,
    /// Events after which it has to hold. Every one when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub on: Vec<String>,
    pub that: String,
}
