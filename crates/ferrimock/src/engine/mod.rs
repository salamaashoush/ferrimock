//! Core mock engine for HTTP request matching and response generation
//!
//! Core mocking engine providing:
//! - Pattern-based request matching
//! - Static response generation
//! - Priority-based mock selection
//! - YAML/JSON configuration support

pub mod chaos;
pub mod diagnostics;
#[cfg(feature = "har")]
pub mod har_diff;
#[cfg(feature = "har")]
pub mod har_export;
pub mod matcher;
pub mod patcher;
#[cfg(feature = "consolidator")]
pub mod recorder_ext;
pub mod registry;
pub mod request_patcher;
pub(crate) mod routing;
pub mod scope;
#[cfg(feature = "consolidator")]
pub mod suggestions;
pub mod types;
pub mod validation;

// Export only engine-specific types
pub use chaos::{
    CHAOS_HEADER, ChaosDecision, ChaosFault, ChaosProfile, CorruptMode, FaultKind, FaultRule,
    LatencyModel, SplitMix64, evaluate_chaos, seed_for_hit,
};
pub use diagnostics::{Criterion, CriterionOutcome, MatchAttempt, MatchReport};
#[cfg(feature = "har")]
pub use har_diff::{
    DiffOptions, DiffReport, DiffSource, DiffSummary, EndpointDiff, EndpointKey, HeaderDiff,
    SchemaChange, SchemaChangeKind, ValueDiff, diff_har_strs, diff_har_vs_mocks, diff_hars,
    diff_mock_configs, diff_mocks_vs_har, diff_sources,
};
#[cfg(feature = "har")]
pub use har_export::{
    ExportHarOptions, export_mocks_to_har, export_mocks_to_har_with_options,
    export_recordings_to_har,
};
pub use matcher::{HostAnswer, MockAction, MockMatch, MockMatcher, SyncMatchResult};
pub use patcher::{PatchPlan, ResponsePatcher};
#[cfg(feature = "consolidator")]
pub use recorder_ext::{ConsolidatedRecording, MockRecorderConsolidationExt};
pub use registry::{
    CoverageReport, Expected, LoadIssue, MockCoverage, MockPack, MockRegistry, UnmatchedReport,
    UnmatchedRequest, VerifyError,
};
pub use request_patcher::RequestPatcher;
#[doc(hidden)]
pub use routing::regex_to_matchit_route;
pub use scope::{ScopeInfo, ScopeManager};
#[cfg(feature = "consolidator")]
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
