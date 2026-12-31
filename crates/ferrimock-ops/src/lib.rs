//! What the `ferrimock` command does, as functions, for a tool that has a command
//! line of its own.
//!
//! Every operation takes plain data and returns its result. Nothing here prints,
//! asks a question or ends the process, so a host shows a result its own way. The
//! `ferrimock` command is one such host.
//!
//! What a host has no use for it leaves out: without the `scripting` feature there
//! is no JavaScript runtime in it, and without `verify` no prover. A file that
//! needs a feature which is off is an error, never a mock that is missing.

// See the note in `ferrimock`'s lib.rs: proving the mock loader's future
// `Send` needs more solver depth than the default allows since
// nightly-2026-08-24, and the limit is per crate rather than inherited.
#![recursion_limit = "256"]

#[cfg(feature = "verify")]
pub mod check;
mod consolidate;
mod create;
pub mod fake;
mod format;
mod har;
mod load;
mod mocks;
mod probe;
mod recordings;
#[cfg(feature = "server")]
mod serve;

pub use consolidate::{Consolidate, Consolidated, consolidate};
pub use create::{CreateMock, Created, create_mock};
pub use ferrimock::profile::{DeclarativeProfile, PlaceholderRule};
pub use ferrimock::services::validate::{
    ValidateContentInput, ValidateInput, ValidateOutput, validate, validate_content,
};
pub use format::{FormattedFile, format_mocks, format_text};
pub use har::{ImportHar, export_har, format_for, import_har, read_har, write_collection};
pub use load::{described_api, load_path, mocks_dir};
pub use mocks::{ListedMock, ShownMock, list_mocks, show_mock};
pub use probe::{Probe, Probed, Rendered, probe};
pub use recordings::{Recording, list_recordings, recordings_dir};
#[cfg(feature = "server")]
pub use serve::{MockServer, MockServerConfig, watch};
