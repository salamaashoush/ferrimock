//! Core mock engine for HTTP request matching and response generation
//!
//! Core mocking engine providing:
//! - Pattern-based request matching
//! - Static response generation
//! - Priority-based mock selection
//! - YAML/JSON configuration support

pub mod diagnostics;
pub mod formal;
pub mod har_export;
pub mod matcher;
pub mod patcher;
pub mod recorder_ext;
pub mod registry;
pub mod request_patcher;
pub(crate) mod routing;
pub mod scope;
pub mod suggestions;
pub mod types;
pub mod validation;

// Export only engine-specific types
pub use diagnostics::{Criterion, CriterionOutcome, MatchAttempt, MatchReport};
pub use formal::{
    FormalViolation, HttpVerificationReport, MachineCheckOptions, MachineVerificationReport,
    TransitionStep, ViolationSeverity, verify_machine, verify_registry_http_invariants,
};
pub use har_export::export_mocks_to_har;
pub use matcher::{MockAction, MockMatch, MockMatcher, SyncMatchResult};
pub use patcher::{PatchPlan, ResponsePatcher};
pub use recorder_ext::{ConsolidatedRecording, MockRecorderConsolidationExt};
pub use registry::{
    CoverageReport, Expected, MockCoverage, MockPack, MockRegistry, UnmatchedReport,
    UnmatchedRequest, VerifyError,
};
pub use request_patcher::RequestPatcher;
pub use scope::{ScopeInfo, ScopeManager};
pub use suggestions::{Suggestion, SuggestionKind, suggest};
pub use types::{
    BodyMatcher, BodySource, HeaderMatcher, HostMatcher, HostScope, MockDefinition, MockRequest,
    PatchOperation, QueryMatcher, RequestContext, RequestMatcher, ResponseGenerator,
    ResponseGeneratorExt, ResponseMode, UrlPattern,
};
pub use validation::{
    CodeSnippet, ErrorType, MockValidator, ValidationError, ValidationResult, ValidationWarning,
    WarningType,
};
