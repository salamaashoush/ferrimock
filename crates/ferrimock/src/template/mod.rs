//! Template engine for dynamic mock responses
//!
//! This module provides a powerful template engine for generating dynamic mock responses
//! using Tera templates with custom functions for fake data generation, request context,
//! and persistent state management.
//!
//! ## Module Structure
//!
//! - `error` - Template error handling and diagnostics
//! - `engine` - Core template engine with LRU caching
//! - `renderer` - Public API for rendering and validating templates
//! - `functions` - Registration of custom Tera functions
//! - `fake_data` - Engine-neutral fake data generator registry
//! - `filters` - Custom Tera filters
//! - `store` - Persistence store and Tera functions
//! - `machine` - Reading and moving the machines a collection declared
//! - `graphql_helpers` - GraphQL-specific template helpers

// Re-export the unified RequestContext from types
pub use crate::types::RequestContext;

// Public modules
pub mod error;
mod renderer;

// Private modules
mod convert;
mod engine;
pub mod entities;
pub mod fake_data;
mod fake_records;
pub(crate) mod fast;
mod filters;
pub(crate) mod functions;
pub mod graphql_helpers;
pub mod machine;
pub mod plugin;
pub mod store;
#[cfg(feature = "uploads")]
mod uploads;

// Re-export public APIs
pub use engine::hash_template;
pub use error::TemplateError;
pub use machine::get_global_machines;
pub use plugin::{TemplateFunction, register_template_function};
pub use renderer::{
    ScopedTemplateRuntime, TemplateRuntime, current_world, render_patch_template, render_template,
    render_template_with_hash, render_template_with_id, render_url_template, validate_template,
};
pub use store::{get_global_persistence_store, set_global_persistence_store};
