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

/// One request, written as `POST /orders/{id}/pay`, or as a mapping with that
/// `request` where there is more to say.
///
/// `{id}` is the instance, `{uuid}` a fresh identifier, and `{ms}` the wait
/// asked of `clock:`. They work in the path, in headers and in JSON strings.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct BoundRequest {
    /// `POST /orders/{id}/pay`
    pub request: String,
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

impl<'de> Deserialize<'de> for BoundRequest {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Whole {
            request: String,
            json: Option<Value>,
            #[serde(default)]
            headers: BTreeMap<String, String>,
            id: Option<String>,
            state: Option<String>,
            #[serde(default)]
            states: BTreeMap<String, StateNames>,
            #[serde(default)]
            vary: Vec<Value>,
        }

        struct Reader;

        impl<'de> serde::de::Visitor<'de> for Reader {
            type Value = BoundRequest;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("`POST /orders/{id}/pay`, or a mapping with that `request`")
            }

            fn visit_str<E: serde::de::Error>(self, line: &str) -> Result<BoundRequest, E> {
                Ok(BoundRequest {
                    request: line.to_string(),
                    ..BoundRequest::default()
                })
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                map: A,
            ) -> Result<BoundRequest, A::Error> {
                let whole = Whole::deserialize(serde::de::value::MapAccessDeserializer::new(map))?;
                Ok(BoundRequest {
                    request: whole.request,
                    json: whole.json,
                    headers: whole.headers,
                    id: whole.id,
                    state: whole.state,
                    states: whole.states,
                    vary: whole.vary,
                })
            }
        }

        let read = deserializer.deserialize_any(Reader)?;
        if read.target().is_none() {
            return Err(serde::de::Error::custom(format!(
                "`{}` is no request: write a method and a path, as in `POST /orders/{{id}}/pay`",
                read.request
            )));
        }
        Ok(read)
    }
}

impl BoundRequest {
    #[must_use]
    pub fn new(method: &str, path: impl AsRef<str>) -> Option<Self> {
        let request = Self {
            request: format!("{method} {}", path.as_ref()),
            ..Self::default()
        };
        request.target().is_some().then_some(request)
    }

    /// The method and the path that it names.
    #[must_use]
    pub fn target(&self) -> Option<(&'static str, &str)> {
        const METHODS: [&str; 5] = ["GET", "POST", "PUT", "PATCH", "DELETE"];

        let (method, path) = self.request.trim().split_once(' ')?;
        let method = METHODS.into_iter().find(|known| *known == method)?;
        let path = path.trim();
        path.starts_with('/').then_some((method, path))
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
