#![deny(clippy::all)]
// See the note in `ferrimock`'s lib.rs: proving the mock loader's future
// `Send` needs more solver depth than the default allows since
// nightly-2026-08-24, and the limit is per crate rather than inherited.
#![recursion_limit = "256"]
// `#[napi]` exports are invoked from JS, not Rust — rustc/clippy see them as
// unused. Suppress crate-wide rather than annotating every binding.
#![allow(dead_code)]

//! Node.js NAPI bindings for the Ferrimock HTTP mocking engine.
//!
//! Exposes both the MSW-style handler API and the declarative mock API to TypeScript/Node.js.
//!
//! Uses NAPI-RS's built-in shared tokio runtime.

mod ai_ns;
mod config;
mod fake_ns;
mod graphql_ns;
mod handler_bridge;
mod http_ns;
mod machine_ns;
mod mcp_ns;
mod request_context;
mod response_ns;
mod server;
mod services;
mod sse_ns;
mod types;
mod uploads_ns;
mod verify;
mod world_ns;
mod ws_ns;
