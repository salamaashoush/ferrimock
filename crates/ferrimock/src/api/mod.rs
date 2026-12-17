//! Mock management API crate
//!
//! Provides HTTP handlers and router for the mock management API endpoints.
//! Routes are prefixed with a configurable prefix (defaults to `/__ferrimock`).

mod bulk;
mod handlers;
mod inspector;
pub mod machines;
mod query;
mod reload;
mod status;
mod store;
pub mod types;
pub mod verify;
mod world;

pub use state::{MockApiConfig, MockApiState};

mod state;

use axum::{
    Router,
    routing::{delete, get, patch, post, put},
};

/// Default route prefix for the mock management API.
pub const DEFAULT_PREFIX: &str = "/__ferrimock";

/// Create the mock management API router with the default prefix (`/__ferrimock`).
///
/// Returns an unfused `Router<MockApiState>` so callers can `.with_state()` or
/// `.merge()` it into a parent router after converting state.
pub fn create_mock_router() -> Router<MockApiState> {
    create_mock_router_with_prefix(DEFAULT_PREFIX)
}

/// Create the mock management API router with a custom route prefix.
///
/// This allows embedders to use their own prefix (e.g., `/__my_app_mock`).
pub fn create_mock_router_with_prefix(prefix: &str) -> Router<MockApiState> {
    let p = prefix.to_string();
    Router::new()
        // Status
        .route(&format!("{p}/status"), get(status::get_status))
        // Reload mocks from config files
        .route(&format!("{p}/reload"), post(reload::reload_mocks))
        // Mock CRUD (uses config syntax directly)
        .route(&format!("{p}/mocks"), post(handlers::create_mock))
        .route(&format!("{p}/mocks"), get(handlers::get_mock))
        .route(&format!("{p}/mocks/{{id}}"), get(handlers::get_mock))
        .route(&format!("{p}/mocks/{{id}}"), put(handlers::update_mock))
        .route(
            &format!("{p}/mocks/{{id}}"),
            axum::routing::patch(handlers::patch_mock),
        )
        .route(&format!("{p}/mocks/{{id}}"), delete(handlers::delete_mock))
        // Scope/filter-based delete (no ID in path)
        .route(&format!("{p}/mocks"), delete(handlers::delete_mock))
        // Bulk operations
        .route(&format!("{p}/bulk"), post(bulk::bulk_operations))
        // Runtime inspector
        .route(&format!("{p}/inspect"), post(inspector::inspect_request))
        // Recording endpoints
        .route(&format!("{p}/recordings"), get(status::get_recordings))
        .route(&format!("{p}/recordings"), delete(status::clear_recordings))
        .route(
            &format!("{p}/recordings/finalize"),
            post(status::finalize_recordings),
        )
        // System-wide enable/disable and mode control
        .route(&format!("{p}/enable"), post(status::enable_system))
        .route(&format!("{p}/disable"), post(status::disable_system))
        .route(&format!("{p}/mode"), post(status::set_mode))
        // Recording start/stop at runtime
        .route(
            &format!("{p}/recording/start"),
            post(status::start_recording),
        )
        .route(&format!("{p}/recording/stop"), post(status::stop_recording))
        // Chaos & fault injection control
        .route(
            &format!("{p}/chaos"),
            put(status::set_chaos).delete(status::clear_chaos),
        )
        .route(&format!("{p}/chaos/reset"), post(status::reset_chaos))
        // Deprecated endpoints
        .route(
            &format!("{p}/scenarios/{{id}}/reset"),
            post(status::reset_scenario),
        )
        // Match counts / verification
        .route(&format!("{p}/calls"), get(verify::get_match_counts))
        .route(&format!("{p}/calls"), delete(verify::reset_match_counts))
        .route(
            &format!("{p}/calls/{{id}}"),
            get(verify::get_mock_match_count),
        )
        // Run-level reports
        .route(&format!("{p}/coverage"), get(verify::get_coverage))
        .route(&format!("{p}/unmatched"), get(verify::get_unmatched))
        .route(&format!("{p}/unmatched"), delete(verify::reset_unmatched))
        .route(&format!("{p}/suggestions"), get(verify::get_suggestions))
        // OpenAPI contract violations inspection
        .merge(if p == DEFAULT_PREFIX {
            verify::router()
        } else {
            verify::router_with_prefix(&p)
        })
        // State machine inspection and control
        .merge(if p == DEFAULT_PREFIX {
            machines::router()
        } else {
            machines::router_with_prefix(&p)
        })
        // Persistence store debugging
        // Entity world: typed, relational state, beside the untyped store
        .route(&format!("{p}/world"), get(world::get_world))
        .route(&format!("{p}/world/reset"), post(world::reset_world))
        .route(&format!("{p}/world/{{entity}}"), get(world::list_entity))
        .route(&format!("{p}/world/{{entity}}"), post(world::create_entity))
        .route(
            &format!("{p}/world/{{entity}}/{{key}}"),
            get(world::get_entity),
        )
        .route(
            &format!("{p}/world/{{entity}}/{{key}}"),
            patch(world::update_entity),
        )
        .route(
            &format!("{p}/world/{{entity}}/{{key}}"),
            delete(world::delete_entity),
        )
        .route(&format!("{p}/store"), get(store::get_all_store))
        .route(&format!("{p}/store"), delete(store::clear_store))
        .route(&format!("{p}/store/{{key}}"), get(store::get_store_key))
        .route(&format!("{p}/store/{{key}}"), post(store::set_store_key))
        .route(
            &format!("{p}/store/{{key}}"),
            delete(store::delete_store_key),
        )
}
