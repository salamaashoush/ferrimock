//! # Ferrimock
//!
//! A high-performance HTTP mocking engine with templates, recording,
//! consolidation, and GraphQL support.
//!
//! ## Quick Start
//!
//! ```rust,ignore
//! use ferrimock::prelude::*;
//!
//! async fn example() -> Result<(), Box<dyn std::error::Error>> {
//!     // Create a mock registry and load mocks from a directory
//!     let registry = MockRegistry::new();
//!     registry.load_from_directory("mocks/").await?;
//!
//!     // Create a matcher to evaluate incoming requests
//!     let matcher = MockMatcher::new(registry);
//!     Ok(())
//! }
//! ```
//!
//! ## Feature Flags
//!
//! | Feature | Default | Description |
//! |---------|---------|-------------|
//! | `engine` | yes | Matching, templates with scalar fake data, state machines, YAML/JSON collections |
//! | `har` | yes (via `consolidator`) | HAR files and recordings: load, convert, compare, write |
//! | `consolidator` | yes | Merging recorded requests into patterns, and suggestions for unmatched ones |
//! | `fake-media` | yes | PNG/JPEG images and PDF documents (embeds a font) |
//! | `mcp` | yes | MCP Streamable HTTP protocol kernel (sessions, OAuth 2.1, manifests) |
//! | `graphql` | no | GraphQL schema introspection |
//! | `spec` | no | Backends derived from OpenAPI, GraphQL and MCP documents |
//! | `server` | no | HTTP server with hot reload and graceful shutdown |
//! | `api` | no | Mock management HTTP API (axum router) |
//! | `proxy` | no | Streaming reverse proxy (mocks first, upstream fallback) |
//! | `schema` | no | JSON schema of the mock format |
//! | `scripting` | no | JS/TS-scripted mock handlers on the embedded QuickJS (`ferrijs`) runtime |
//! | `full` | no | Everything |
//!
//! To answer requests from mocks and nothing else, take
//! `default-features = false, features = ["engine"]`.

// `load_from_directory` joins futures over an `async fn` that itself returns
// `impl Future`, and proving that chain `Send` walks a layer per combinator.
// Since nightly-2026-08-24 the solver runs out of depth doing it, and what
// fails is not the future but whatever transitively awaits it -- an axum
// handler in `api`, with an error naming neither. Boxing the inner futures
// does not help: the coercion needs the same `Send` proof, so it overflows in
// the same place while costing an allocation per file. The depth is the
// constraint, so the depth is what is raised.
#![recursion_limit = "256"]

// ---------------------------------------------------------------------------
// Core (always available when engine is enabled)
// ---------------------------------------------------------------------------

/// The library error type ([`FerrimockError`]) and [`Result`] alias.
pub mod error;
pub use error::{FerrimockError, Result};

#[cfg(feature = "engine")]
pub mod files;
/// Reading files, or URLs in a browser
#[cfg(feature = "type-detector")]
pub mod fs;
#[cfg(feature = "uploads")]
pub mod storage;
#[cfg(feature = "engine")]
mod task;
#[cfg(feature = "engine")]
pub mod uploads;

#[cfg(feature = "type-detector")]
mod written;

/// Reading and writing YAML
pub mod yaml;

/// Thread-safe persistence store for stateful mocking
#[cfg(feature = "engine")]
pub mod core;

/// HTTP mock types: request matching, URL patterns, response generation
#[cfg(feature = "engine")]
pub mod types;

/// Mock configuration parsing (YAML/JSON) and HAR file loading
#[cfg(feature = "engine")]
pub mod config;

/// HTTP request/response recording for mock generation
#[cfg(feature = "har")]
pub mod recorder;

/// Template rendering engine with fake data integration
#[cfg(feature = "engine")]
pub mod template;

/// Domain knowledge plugged into consolidation and type detection
#[cfg(feature = "type-detector")]
pub mod profile;

/// Smart mock consolidation with pattern detection (90%+ reduction)
#[cfg(feature = "consolidator")]
pub mod consolidator;

/// Core mock engine: registry, matcher, validation, scopes
#[cfg(feature = "engine")]
pub mod engine;

/// Ergonomic builder API for handler-based mock definitions (MSW-style)
#[cfg(feature = "engine")]
pub mod handler;

#[cfg(feature = "engine")]
pub mod streaming;

#[cfg(feature = "engine")]
pub mod ai;

/// Service layer — pure execution logic with no CLI/UI coupling.
/// Used by NAPI bindings, TS CLI, and Rust consumers.
#[cfg(feature = "engine")]
pub mod services;

// ---------------------------------------------------------------------------
// Optional features
// ---------------------------------------------------------------------------

/// Fake data generators for realistic mock responses
#[cfg(feature = "fake-data")]
pub mod fake_data;

#[cfg(feature = "fake-data")]
mod rfc3339;

/// Semantic type detection from field names and JSON values
#[cfg(feature = "type-detector")]
pub mod type_detector;

/// Template code generation from detected types
#[cfg(feature = "codegen")]
pub mod codegen;

/// GraphQL schema introspection and mock generation
#[cfg(feature = "graphql")]
pub mod graphql;

/// First-class Model Context Protocol (MCP) kernel (Streamable HTTP, sessions, OAuth 2.1, manifests)
#[cfg(feature = "mcp")]
pub mod mcp;

#[cfg(feature = "spec")]
pub mod spec;

/// HTTP server utilities: hot reload, graceful shutdown, state management
#[cfg(feature = "server")]
pub mod server;

/// Mock management HTTP API (axum router)
#[cfg(feature = "api")]
pub mod api;

/// Tracing target of the line a server writes per request.
pub const REQUEST_LOG: &str = "ferrimock::requests";

/// Reverse proxy: mocks first, upstream for everything else
#[cfg(feature = "proxy")]
pub mod proxy;

/// JS-scripted mock handlers on an embedded QuickJS engine
#[cfg(feature = "scripting")]
pub mod scripting;

// ---------------------------------------------------------------------------
// Prelude - the most commonly used types for quick imports
// ---------------------------------------------------------------------------

/// Common imports for working with ferrimock
///
/// ```rust
/// use ferrimock::prelude::*;
/// ```
#[cfg(feature = "engine")]
pub mod prelude {
    // Engine essentials
    pub use crate::engine::{MockMatcher, MockRegistry};

    // Config types
    pub use crate::config::{MockCollectionConfig, MockConfig};

    // Request types
    pub use crate::types::RequestContext;

    // Template rendering
    pub use crate::template::render_template;

    // Recording
    #[cfg(feature = "har")]
    pub use crate::recorder::MockRecorder;

    // Persistence
    pub use crate::core::PersistenceStore;

    // Handler API
    pub use crate::handler::{DynamicResponseExt, HttpResponse, IntoHandlerFn};
    pub use crate::types::{DynamicResponse, HandlerFn};
}
