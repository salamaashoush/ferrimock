//! Server utilities for ferrimock: hot reload, graceful shutdown, and state management
//!
//! Provides infrastructure for running ferrimock as an HTTP server:
//! - `MockState` - Mock system state (registry + matcher + recorder)
//! - `HotReloadManager` - Automatic mock reloading on file changes
//! - `Listeners` - The sockets of a server, both loopback addresses for `localhost`
//! - `serve_with_graceful_shutdown` - HTTP server with graceful shutdown

#[cfg(feature = "hot-reload")]
pub mod debouncer;
#[cfg(feature = "hot-reload")]
pub mod file_watcher;
#[cfg(feature = "spec")]
pub mod graphql_sub;
#[cfg(feature = "hot-reload")]
pub mod hot_reload;
pub mod listen;
pub mod serve;
pub mod sse;
pub mod state;
pub mod ws;

#[cfg(feature = "hot-reload")]
pub use debouncer::{DebouncedEvent, EventDebouncer};
#[cfg(feature = "hot-reload")]
pub use file_watcher::{FileEvent, FileEventFilter, FileWatcher};
#[cfg(feature = "hot-reload")]
pub use hot_reload::{HotReloadConfig, HotReloadManager};
pub use listen::Listeners;
pub use serve::serve_with_graceful_shutdown;
pub use state::{ConsolidateOptions, MockState, StopRecordingResult};
