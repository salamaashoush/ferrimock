//! State machine inspection and control endpoints (`/__ferrimock/machines`).
//!
//! Lets test runners, Playwright fixtures, and curl scripts inspect declared
//! machines, read instance state, fire transitions, force-set states for setup,
//! and reset instances + coverage between tests.

use super::MockApiState;
use crate::core::machine::{
    Fired, InstanceSnapshot, MachineCoverage, MachineError, MachineSummary,
};
use axum::{
    Json, Router,
    extract::{Path, State},
    http::StatusCode,
    response::IntoResponse,
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MachinesListResponse {
    pub machines: Vec<MachineSummary>,
    pub coverage: MachineCoverage,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EdgeSpec {
    pub event: String,
    pub target: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub guard: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TimerSpec {
    pub after_ms: u64,
    pub target: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StateSpec {
    pub name: String,
    pub weight: f64,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub empty: Vec<String>,
    pub on: Vec<EdgeSpec>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub after: Vec<TimerSpec>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MachineDetailResponse {
    pub name: String,
    pub initial: Option<String>,
    pub states: Vec<StateSpec>,
    pub global_on: Vec<EdgeSpec>,
    pub guards: Vec<String>,
    pub instances: Vec<InstanceSnapshot>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MachineInstanceResponse {
    pub machine: String,
    pub key: String,
    pub state: String,
    pub since_ms: u64,
    pub allowed_events: Vec<String>,
}

#[derive(Debug, Deserialize)]
pub struct FireEventRequest {
    pub event: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FireMovedResponse {
    pub from: String,
    pub to: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FireConflictResponse {
    pub from: String,
    pub reason: &'static str,
    pub guard: Option<String>,
    pub allowed: Vec<String>,
}

#[derive(Debug, Deserialize)]
pub struct ForceStateRequest {
    pub state: String,
}

fn error_response(
    status: StatusCode,
    message: impl std::fmt::Display,
) -> (StatusCode, Json<JsonValue>) {
    (
        status,
        Json(serde_json::json!({ "error": message.to_string() })),
    )
}

/// `GET /__ferrimock/machines` — list all declared machines and state/edge coverage.
pub async fn list_machines(State(app_state): State<MockApiState>) -> impl IntoResponse {
    let machines = app_state.mock.mock_registry.machines();
    Json(MachinesListResponse {
        machines: machines.list_machines(),
        coverage: machines.coverage(),
    })
}

/// `GET /__ferrimock/machines/{name}` — machine specification and live instances.
pub async fn get_machine(
    State(app_state): State<MockApiState>,
    Path(name): Path<String>,
) -> impl IntoResponse {
    let machines = app_state.mock.mock_registry.machines();
    let Some(declared) = machines.get(&name) else {
        return error_response(
            StatusCode::NOT_FOUND,
            format!("no machine `{name}` is declared"),
        )
        .into_response();
    };

    let states = declared
        .states()
        .iter()
        .map(|s| StateSpec {
            name: s.name.to_string(),
            weight: s.weight,
            empty: s
                .empty
                .iter()
                .map(std::string::ToString::to_string)
                .collect(),
            on: s
                .on
                .iter()
                .map(|e| EdgeSpec {
                    event: e.event.to_string(),
                    target: e.target.to_string(),
                    guard: e.guard.as_ref().map(std::string::ToString::to_string),
                })
                .collect(),
            after: s
                .after
                .iter()
                .map(|t| TimerSpec {
                    after_ms: u64::try_from(t.after.as_millis()).unwrap_or(u64::MAX),
                    target: t.target.to_string(),
                })
                .collect(),
        })
        .collect();

    let global_on = declared
        .global()
        .iter()
        .map(|e| EdgeSpec {
            event: e.event.to_string(),
            target: e.target.to_string(),
            guard: e.guard.as_ref().map(std::string::ToString::to_string),
        })
        .collect();

    Json(MachineDetailResponse {
        initial: declared.initial().map(|s| s.name.to_string()),
        states,
        global_on,
        guards: machines.guard_names(&name),
        instances: machines.instances_of(&name),
        name,
    })
    .into_response()
}

/// `GET /__ferrimock/machines/{name}/{key}` — read one machine instance's state.
pub async fn get_instance(
    State(app_state): State<MockApiState>,
    Path((name, key)): Path<(String, String)>,
) -> impl IntoResponse {
    let machines = app_state.mock.mock_registry.machines();
    match machines.instance_snapshot(&name, &key) {
        Some(snapshot) => Json(MachineInstanceResponse {
            machine: name,
            key: snapshot.key,
            state: snapshot.state,
            since_ms: snapshot.since_ms,
            allowed_events: snapshot.allowed_events,
        })
        .into_response(),
        None => error_response(
            StatusCode::NOT_FOUND,
            format!("no machine `{name}` is declared"),
        )
        .into_response(),
    }
}

/// `POST /__ferrimock/machines/{name}/{key}/fire` — fire an event on an instance.
pub async fn fire_event(
    State(app_state): State<MockApiState>,
    Path((name, key)): Path<(String, String)>,
    Json(payload): Json<FireEventRequest>,
) -> impl IntoResponse {
    let machines = app_state.mock.mock_registry.machines();
    match machines.fire_with_context(&name, &key, &payload.event, None) {
        Fired::Moved { from, to } => (
            StatusCode::OK,
            Json(FireMovedResponse {
                from: from.to_string(),
                to: to.to_string(),
            }),
        )
            .into_response(),
        Fired::NoEdge { from } => (
            StatusCode::CONFLICT,
            Json(FireConflictResponse {
                from: from.to_string(),
                reason: "no_edge",
                guard: None,
                allowed: machines.allowed_events(&name, &key),
            }),
        )
            .into_response(),
        Fired::Refused { from, guard } => (
            StatusCode::CONFLICT,
            Json(FireConflictResponse {
                from: from.to_string(),
                reason: "refused",
                guard: Some(guard.to_string()),
                allowed: machines.allowed_events(&name, &key),
            }),
        )
            .into_response(),
        Fired::NoSuchMachine => error_response(
            StatusCode::NOT_FOUND,
            format!("no machine `{name}` is declared"),
        )
        .into_response(),
    }
}

/// `PUT /__ferrimock/machines/{name}/{key}` — force-set an instance's state.
pub async fn force_state(
    State(app_state): State<MockApiState>,
    Path((name, key)): Path<(String, String)>,
    Json(payload): Json<ForceStateRequest>,
) -> impl IntoResponse {
    let machines = app_state.mock.mock_registry.machines();
    match machines.force_state(&name, &key, &payload.state) {
        Ok(()) => match machines.instance_snapshot(&name, &key) {
            Some(snapshot) => (
                StatusCode::OK,
                Json(MachineInstanceResponse {
                    machine: name,
                    key: snapshot.key,
                    state: snapshot.state,
                    since_ms: snapshot.since_ms,
                    allowed_events: snapshot.allowed_events,
                }),
            )
                .into_response(),
            None => error_response(
                StatusCode::NOT_FOUND,
                format!("no machine `{name}` is declared"),
            )
            .into_response(),
        },
        Err(MachineError::NoSuchMachine(m)) => error_response(
            StatusCode::NOT_FOUND,
            format!("no machine `{m}` is declared"),
        )
        .into_response(),
        Err(MachineError::NoSuchState { machine, state }) => error_response(
            StatusCode::BAD_REQUEST,
            format!("machine `{machine}` has no state `{state}`"),
        )
        .into_response(),
    }
}

/// `POST /__ferrimock/machines/reset` — reset all machine instances and coverage.
pub async fn reset_machines(State(app_state): State<MockApiState>) -> impl IntoResponse {
    app_state.mock.mock_registry.machines().reset();
    (StatusCode::OK, Json(serde_json::json!({ "reset": true })))
}

/// Router exposing state machine management endpoints under the default
/// `/__ferrimock` prefix.
pub fn router() -> Router<MockApiState> {
    router_with_prefix(super::DEFAULT_PREFIX)
}

/// Router exposing state machine management endpoints under `prefix`.
pub fn router_with_prefix(prefix: &str) -> Router<MockApiState> {
    Router::new()
        .route(&format!("{prefix}/machines"), get(list_machines))
        .route(&format!("{prefix}/machines/reset"), post(reset_machines))
        .route(&format!("{prefix}/machines/{{name}}"), get(get_machine))
        .route(
            &format!("{prefix}/machines/{{name}}/{{key}}"),
            get(get_instance).put(force_state),
        )
        .route(
            &format!("{prefix}/machines/{{name}}/{{key}}/fire"),
            post(fire_event),
        )
}
