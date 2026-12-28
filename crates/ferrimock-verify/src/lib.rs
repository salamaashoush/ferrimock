//! # ferrimock-verify
//!
//! Pure-Rust formal verification, symbolic finite automata (SFA / minterm-DFA),
//! exact request-lattice proofs, JSON Schema witness generation, contract
//! soundness, and World algebraic consistency verification for `ferrimock`.
//!
//! Zero C++/FFI dependencies (100% pure Rust).

pub mod ai_oracle;
pub mod conformance;
pub mod differential;
pub mod evidence;
mod kernel;
pub mod lattice;
pub mod linearizability;
pub mod mcp_oracle;
pub mod report;
pub mod repro;
pub mod schema_witness;
pub mod sfa;
pub mod shrink;
pub mod tefsm;
pub mod trace_rv;
pub mod verdict;
pub mod world_check;

use std::sync::Arc;
use std::time::Instant;

use ferrimock::config::MockCollectionConfig;
use ferrimock::config::serve::Behaviour;
use ferrimock::core::world::Binding;
use ferrimock::engine::MockRegistry;
use ferrimock::graphql::introspection::ParsedSchema;
use ferrimock::mcp::manifest::McpManifest;
use ferrimock::spec::infer::graphql::parse_sdl;
use ferrimock::spec::infer::openapi::{OperationTable, parse_openapi};

pub use ai_oracle::{
    AiStreamCheckResult, AiStreamProtocol, ReassembledToolCall, check_ai_endpoint,
    check_ai_endpoint_with_timeout, check_sse_stream, extract_tool_schemas_from_request,
};
pub use conformance::{ConformanceOptions, LearnedMachine, check_conformance, learn_machine};
pub use differential::{DiffMode, DifferentialConfig, check_against_live};
pub use evidence::{Evidence, Proof};
pub use linearizability::{
    BoundedStalenessSpec, CrudSpec, IdempotencySpec, LinearizabilityConfig, LinearizabilityOutcome,
    McpSessionSpec, OptimisticCasSpec, PaginationSpec, SequentialSpec, TimedOp,
    check_linearizability, run_concurrent_protocol_checks,
    run_concurrent_protocol_checks_with_context,
};
pub use mcp_oracle::{McpCheckConfig, McpTarget, check_mcp_server, lint_mcp_manifest_security};
pub use report::{CheckOutcome, CheckReport, SummaryCounts};
pub use repro::{ReproFormat, export_repro};
pub use schema_witness::{
    BreakingChange, SchemaExpr, breaking_changes_to_findings, check_subtype, diff_openapi_breaking,
    generate_witness,
};
pub use schema_witness::{
    check_json_schema_subtype, check_openapi_baseline, check_openapi_baseline_str,
};
pub use sfa::{ByteSet, MintermPartition, OptionSfa, RegAst, Sfa};
pub use shrink::{
    SymbolicStep, shrink_json_value, shrink_json_value_with_budget, shrink_sequence_async,
    shrink_sequence_async_with_budget, shrink_step_async, shrink_step_async_with_budget,
};
pub use tefsm::{
    TefsmModel, TefsmOutput, check_machines_and_invariants, export_quint, export_quint_model,
};
pub use trace_rv::{TraceEvent, TraceProtocol, check_har_trace, parse_har_trace};
pub use verdict::{
    CheckCategory, CheckConfig, CheckFinding, ConcreteRequest, Counterexample, DiagnosticSeverity,
    FindingVerdict, ProofVerdict, TraceStep, UncheckedReason,
};

/// Top-level formal verification facade over a [`MockRegistry`] and optional
/// API specifications (OpenAPI, MCP, GraphQL, `MockCollectionConfig`, `Behaviour`).
pub struct Verifier<'a> {
    registry: &'a MockRegistry,
    config: CheckConfig,
    openapi_tables: Vec<Arc<OperationTable>>,
    mcp_manifests: Vec<Arc<McpManifest>>,
    graphql_schemas: Vec<Arc<ParsedSchema>>,
    serve_behaviours: Vec<Behaviour>,
    collection_configs: Vec<MockCollectionConfig>,
}

impl<'a> Verifier<'a> {
    /// Create a new [`Verifier`] targeting `registry` with default [`CheckConfig`].
    #[must_use]
    pub fn new(registry: &'a MockRegistry) -> Self {
        Self {
            registry,
            config: CheckConfig::default(),
            openapi_tables: Vec::new(),
            mcp_manifests: Vec::new(),
            graphql_schemas: Vec::new(),
            serve_behaviours: Vec::new(),
            collection_configs: Vec::new(),
        }
    }

    /// Override the verification configuration.
    #[must_use]
    pub fn with_config(mut self, config: CheckConfig) -> Self {
        self.config = config;
        self
    }

    /// Attach a parsed OpenAPI 3.0 / 3.1 [`OperationTable`] for surface
    /// completeness, response contract subsumption, and serve-behaviour checks.
    #[must_use]
    pub fn with_openapi(mut self, table: Arc<OperationTable>) -> Self {
        self.openapi_tables.push(table);
        self
    }

    /// Parse and attach an OpenAPI 3.0 / 3.1 YAML or JSON document.
    pub fn with_openapi_str(self, source: &str) -> ferrimock::Result<Self> {
        let (table, _) = parse_openapi(source)?;
        Ok(self.with_openapi(Arc::new(table)))
    }

    /// Attach a parsed [`McpManifest`] for MCP tool/resource/prompt completeness
    /// and `outputSchema` contract checks.
    #[must_use]
    pub fn with_mcp_manifest(mut self, manifest: Arc<McpManifest>) -> Self {
        self.mcp_manifests.push(manifest);
        self
    }

    /// Parse and attach an MCP manifest JSON or YAML document.
    pub fn with_mcp_manifest_str(self, source: &str) -> ferrimock::Result<Self> {
        let manifest = McpManifest::parse_str(source)?;
        Ok(self.with_mcp_manifest(Arc::new(manifest)))
    }

    /// Attach a parsed GraphQL [`ParsedSchema`] for root field completeness checks.
    #[must_use]
    pub fn with_graphql_sdl(mut self, schema: Arc<ParsedSchema>) -> Self {
        self.graphql_schemas.push(schema);
        self
    }

    /// Parse and attach a GraphQL SDL document.
    pub fn with_graphql_sdl_str(self, sdl: &str) -> ferrimock::Result<Self> {
        let parsed = parse_sdl(sdl)?;
        Ok(self.with_graphql_sdl(Arc::new(parsed)))
    }

    /// Attach a [`Behaviour`] configuration (e.g. `soft_delete`, `problem_json`,
    /// `validate: strict`) for algebraic consistency checking against OpenAPI specs.
    #[must_use]
    pub fn with_serve_behaviour(mut self, behaviour: Behaviour) -> Self {
        if !behaviour.is_none() && !self.serve_behaviours.contains(&behaviour) {
            self.serve_behaviours.push(behaviour);
        }
        self
    }

    /// Attach a [`MockCollectionConfig`] to also check `responses`, `refused`,
    /// and `serve:` behaviour blocks.
    #[must_use]
    pub fn with_collection_config(mut self, config: MockCollectionConfig) -> Self {
        for mock in &config.mocks {
            if let Some(ref serve) = mock.serve {
                let b = serve.behaviour;
                if !b.is_none() && !self.serve_behaviours.contains(&b) {
                    self.serve_behaviours.push(b);
                }
            }
        }
        self.collection_configs.push(config);
        self
    }

    /// Run all enabled verification checks and return an aggregated [`CheckReport`].
    #[must_use]
    pub fn run(&self) -> CheckReport {
        let start = Instant::now();
        let mut findings: Vec<CheckFinding> = Vec::new();
        let mut proofs: Vec<Proof> = Vec::new();
        let mut sampled_ok_count = 0usize;
        let mut bounded_ok_count = 0usize;

        findings.extend(load_issue_findings(self.registry));

        // Combine explicitly attached specs with any specs already loaded in `registry.world()`
        let mut openapi_tables = self.openapi_tables.clone();
        let mut mcp_manifests = self.mcp_manifests.clone();
        let mut graphql_schemas = self.graphql_schemas.clone();

        for loaded in self.registry.world().schemas() {
            // Types of its own promise nobody a path.
            if loaded.path == ferrimock::spec::define::source() {
                continue;
            }
            match loaded.binding {
                Binding::OpenApi(table) => {
                    if !openapi_tables.iter().any(|t| Arc::ptr_eq(t, &table)) {
                        openapi_tables.push(table);
                    }
                }
                Binding::Mcp(manifest) => {
                    if !mcp_manifests.iter().any(|m| Arc::ptr_eq(m, &manifest)) {
                        mcp_manifests.push(manifest);
                    }
                }
                Binding::GraphQL(schema) => {
                    if !graphql_schemas.iter().any(|g| Arc::ptr_eq(g, &schema)) {
                        graphql_schemas.push(schema);
                    }
                }
            }
        }

        // Pillar 1B: Exact Routing Lattice Proofs
        if self.config.includes(CheckCategory::Routing) {
            let routing = lattice::verify_routing(self.registry, &self.config);
            proofs.extend(routing.proofs);
            findings.extend(routing.findings);
        }

        // Pillar 1C: API Surface Completeness + Response Contracts + Tera Static Analysis
        if self.config.includes(CheckCategory::Contract) {
            let completeness = schema_witness::check_api_surface_completeness(
                self.registry,
                &openapi_tables,
                &mcp_manifests,
                &graphql_schemas,
                &self.config,
            );
            proofs.extend(completeness.proofs);
            sampled_ok_count += completeness.sampled_ok_count;
            findings.extend(completeness.findings);

            let contracts = schema_witness::check_response_contracts(
                self.registry,
                &openapi_tables,
                &mcp_manifests,
                &self.collection_configs,
                &self.config,
            );
            proofs.extend(contracts.proofs);
            sampled_ok_count += contracts.sampled_ok_count;
            findings.extend(contracts.findings);
        }

        // Pillar 1C: World / EntityGraph / Serve Algebraic Consistency
        if self.config.includes(CheckCategory::World) {
            let world_out = world_check::check_world_consistency(
                self.registry.world(),
                &openapi_tables,
                &self.serve_behaviours,
            );
            proofs.extend(world_out.proofs);
            findings.extend(world_out.findings);
        }

        // Pillar 2: Timed EFSM Model Checking & Plain-English Invariants
        if self.config.includes(CheckCategory::Machine)
            || self.config.includes(CheckCategory::Invariant)
        {
            let tefsm_out = tefsm::check_machines_and_invariants(
                self.registry,
                &self.collection_configs,
                &self.config,
            );
            proofs.extend(tefsm_out.proofs);
            bounded_ok_count += tefsm_out.bounded_ok_count;
            findings.extend(tefsm_out.findings);
        }

        // Pillar 5 (Offline): MCP Manifest Static Security / Tool-Poisoning Lint
        if self.config.includes(CheckCategory::Mcp) {
            for manifest in &mcp_manifests {
                let sec_findings = mcp_oracle::lint_mcp_manifest_security(manifest);
                if sec_findings.is_empty() {
                    // A pattern lint: silence means no known pattern, not safety.
                    sampled_ok_count += 1;
                } else {
                    findings.extend(sec_findings);
                }
            }
        }

        // Surface explicit Unchecked (`U090`) findings when online/trace-only categories
        // are requested during offline `Verifier::run()` instead of silently passing.
        for &(category, requirement, hint) in &[
            (
                CheckCategory::Ai,
                "`check ai` (live SSE endpoint verification)",
                "Run `ferrimock check ai <URL> --protocol <PROTOCOL>` or `check_ai_endpoint_with_timeout(...)`.",
            ),
            (
                CheckCategory::Trace,
                "`check trace <HAR>` (HAR trace runtime verification)",
                "Run `ferrimock check trace <HAR>` or `check_har_trace(...)`.",
            ),
            (
                CheckCategory::Differential,
                "`check live <URL>` (live differential verification)",
                "Run `ferrimock check live <URL>` or `check_against_live(...)`.",
            ),
            (
                CheckCategory::Linearizability,
                "`check live <URL> --sandbox --concurrency <N>` (concurrent linearizability verification)",
                "Run `ferrimock check live <URL> --sandbox --concurrency <N>` or `check_linearizability(...)`.",
            ),
            (
                CheckCategory::Conformance,
                "`check conform <URL>` (a running implementation)",
                "Run `ferrimock check conform <URL> <PATH>` or `check_conformance(...)`.",
            ),
        ] {
            if self.config.includes(category) {
                findings.push(CheckFinding {
                    code: "U090".to_string(),
                    rule: "offline-category-requires-runtime".to_string(),
                    category,
                    severity: DiagnosticSeverity::Info,
                    verdict: FindingVerdict::Unchecked,
                    subject: category.as_str().to_string(),
                    message: format!(
                        "Category `{category}` cannot be verified offline by `Verifier::run()`; it requires {requirement}."
                    ),
                    location: None,
                    fix_hint: Some(hint.to_string()),
                    counterexample: None,
                });
            }
        }

        let elapsed_ms = u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX);
        CheckReport::from_outcome(
            CheckOutcome {
                findings,
                proofs,
                sampled_ok_count,
                bounded_ok_count,
                elapsed_ms,
            },
            &self.config,
        )
    }
}

/// One `E002` finding per input the registry was handed and could not load.
///
/// Everything else in a report is about what *did* load, so without these a
/// file that failed to parse reads as a file with nothing wrong in it.
#[must_use]
pub fn load_issue_findings(registry: &MockRegistry) -> Vec<CheckFinding> {
    registry
        .load_issues()
        .into_iter()
        .map(|issue| CheckFinding {
            code: "E002".to_string(),
            rule: "input-not-loaded".to_string(),
            category: CheckCategory::Routing,
            severity: DiagnosticSeverity::Error,
            verdict: FindingVerdict::Unchecked,
            subject: issue.subject.clone(),
            message: format!(
                "`{}` was not loaded and nothing in it was checked: {}",
                issue.subject, issue.message
            ),
            location: issue.file,
            fix_hint: Some(
                "Fix the input, or accept `input-not-loaded` if it is meant to be ignored."
                    .to_string(),
            ),
            counterexample: None,
        })
        .collect()
}
