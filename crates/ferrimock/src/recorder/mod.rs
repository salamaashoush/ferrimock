//! HTTP request/response recording for mock generation
//!
//! This crate provides functionality to record HTTP interactions and save them
//! in various formats including mock collections (JSON, YAML, TOML) and HAR files.
//!
//! ## Features
//!
//! - Record HTTP requests and responses
//! - Multiple output formats: JSON, YAML, TOML, HAR
//! - Streaming writes for low memory overhead
//! - GraphQL request detection
//! - Gzip decompression
//! - Flexible filtering options
//! - Auto-export on error with context
//!
//! ## Example
//!
//! ```rust,no_run
//! use ferrimock::recorder::{MockRecorder, RecordingFormat};
//! use http::{Method, StatusCode, HeaderMap};
//! use bytes::Bytes;
//! use std::time::Duration;
//!
//! #[tokio::main]
//! async fn main() -> ferrimock::Result<()> {
//!     // Create a recorder
//!     let recorder = MockRecorder::new("my-session", "./recordings");
//!
//!     // Initialize for streaming
//!     recorder.init_file().await?;
//!
//!     // Record an interaction
//!     recorder.record(
//!         &Method::GET,
//!         "/api/users",
//!         None,
//!         &HeaderMap::new(),
//!         None,
//!         StatusCode::OK,
//!         &HeaderMap::new(),
//!         &Bytes::from(r#"[{"id": 1, "name": "Alice"}]"#),
//!         Duration::from_millis(50),
//!     ).await?;
//!
//!     // Finalize the recording
//!     recorder.finalize_file().await?;
//!
//!     Ok(())
//! }
//! ```

pub mod filters;
mod formats;
pub(crate) mod har;
mod mocks;
mod redact;
mod session;
mod store;
mod types;

// Re-export the main recorder and public types
pub use filters::RecordingFilterOptions;
pub use formats::RecordingFormat;
pub(crate) use mocks::body_file;
#[cfg(all(feature = "spec", feature = "consolidator"))]
pub(crate) use mocks::mocks_of;
pub use session::load_interactions;
pub use types::{
    RecordedInteraction, RecordedRequest, RecordedResponse, RecordedSseEvent, RecordingSession,
    format_sse_events,
};

// Re-export the main recorder
mod mock_recorder;
pub use mock_recorder::{Exchange, MockRecorder};
#[cfg(feature = "consolidator")]
pub(crate) use types::as_text;
