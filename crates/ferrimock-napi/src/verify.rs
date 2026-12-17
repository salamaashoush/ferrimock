//! Formal verification NAPI bindings backed by `ferrimock-verify`.
//!
//! Exposes:
//! - [`check_registry`] (invoked by `FerrimockServer::check`)
//! - [`check_mocks`] (standalone async NAPI entry point for `services.check`)

use std::path::Path;
use std::sync::Arc;

use ferrimock::config::invariants::InvariantConfig;
use ferrimock::config::{HarLoader, MockCollectionConfig};
use ferrimock::engine::MockRegistry;
use ferrimock::engine::registry::DirLoadOptions;
use ferrimock::spec::infer::openapi::{OperationTable, parse_openapi};
use ferrimock_verify::{
    CheckCategory, CheckConfig, CheckFinding, CheckReport, ReproFormat, SummaryCounts, TefsmModel,
    Verifier, check_har_trace, export_quint_model, export_repro,
};
use napi::bindgen_prelude::*;
use napi_derive::napi;
use serde::{Deserialize, Serialize};

/// Shared verification options parsed from JSON.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct CheckOptionsDto {
    #[serde(default)]
    rules: Option<Vec<String>>,
    #[serde(default)]
    max_depth: Option<usize>,
    #[serde(default)]
    max_states: Option<usize>,
    #[serde(default)]
    accept: Option<Vec<String>>,
    #[serde(default)]
    lenient: Option<bool>,
    #[serde(default)]
    openapi: Option<Vec<String>>,
    #[serde(default)]
    mcp_manifest: Option<Vec<String>>,
    #[serde(default)]
    graphql: Option<Vec<String>>,
    #[serde(default)]
    export_repro: Option<String>,
    #[serde(default)]
    base_url: Option<String>,
    #[serde(default)]
    include_sarif: Option<bool>,
    #[serde(default)]
    include_text: Option<bool>,
    #[serde(default)]
    export_quint: Option<bool>,
}

/// Options for standalone `check_mocks` (`services.check`).
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ServiceCheckOptionsDto {
    #[serde(default)]
    dir: Option<String>,
    #[serde(default)]
    file: Option<String>,
    #[serde(default)]
    trace: Option<String>,
    #[serde(flatten)]
    common: CheckOptionsDto,
}

/// JSON response payload returned to TypeScript callers.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct CheckReportPayload {
    ok: bool,
    proved_count: usize,
    violated_count: usize,
    bounded_ok_count: usize,
    unchecked_count: usize,
    elapsed_ms: u64,
    summary_counts: SummaryCounts,
    findings: Vec<CheckFinding>,
    #[serde(skip_serializing_if = "Option::is_none")]
    text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    sarif: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    repro: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    quint: Option<String>,
}

fn parse_rule_category(raw: &str) -> Result<CheckCategory> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "routing" => Ok(CheckCategory::Routing),
        "contract" => Ok(CheckCategory::Contract),
        "world" => Ok(CheckCategory::World),
        "machine" => Ok(CheckCategory::Machine),
        "invariant" => Ok(CheckCategory::Invariant),
        "mcp" => Ok(CheckCategory::Mcp),
        "ai" => Ok(CheckCategory::Ai),
        "trace" => Ok(CheckCategory::Trace),
        "differential" => Ok(CheckCategory::Differential),
        "linearizability" => Ok(CheckCategory::Linearizability),
        other => Err(Error::from_reason(format!(
            "Unknown verification rule category: `{other}`"
        ))),
    }
}

fn parse_repro_format(raw: &str) -> Result<ReproFormat> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "curl" => Ok(ReproFormat::Curl),
        "vitest" => Ok(ReproFormat::Vitest),
        "rust" => Ok(ReproFormat::Rust),
        "har" => Ok(ReproFormat::Har),
        other => Err(Error::from_reason(format!(
            "Unsupported exportRepro format `{other}`; expected one of: curl, vitest, rust, har"
        ))),
    }
}

fn build_check_config(opts: &CheckOptionsDto) -> Result<CheckConfig> {
    let mut config = CheckConfig::default();

    if let Some(ref rules) = opts.rules {
        let mut parsed = Vec::with_capacity(rules.len());
        for raw in rules {
            if raw.trim().eq_ignore_ascii_case("all") {
                parsed.extend([
                    CheckCategory::Routing,
                    CheckCategory::Contract,
                    CheckCategory::World,
                    CheckCategory::Machine,
                    CheckCategory::Invariant,
                    CheckCategory::Mcp,
                    CheckCategory::Ai,
                    CheckCategory::Trace,
                    CheckCategory::Differential,
                    CheckCategory::Linearizability,
                ]);
            } else {
                parsed.push(parse_rule_category(raw)?);
            }
        }
        config = config.with_rules(parsed);
    }

    if let Some(depth) = opts.max_depth {
        config.max_depth = depth;
    }
    if let Some(max_states) = opts.max_states {
        config = config.with_max_states(max_states);
    }
    if let Some(lenient) = opts.lenient {
        config = config.with_lenient(lenient);
    }
    if let Some(ref accept) = opts.accept {
        for entry in accept {
            let trimmed = entry.trim();
            if trimmed.is_empty() {
                continue;
            }
            config = config.accept_rule(trimmed);
            // Support friendly rule aliases alongside exact diagnostic rule IDs and codes.
            match trimmed {
                "dead-mock" => {
                    config = config.accept_rule("shadowed-mock").accept_rule("V002");
                }
                "shadowed-mock" => {
                    config = config.accept_rule("V002");
                }
                "unsat-matcher" => {
                    config = config
                        .accept_rule("unsatisfiable-matcher")
                        .accept_rule("V001");
                }
                _ => {}
            }
        }
    }

    Ok(config)
}

/// Read content from either an inline YAML/JSON/SDL/HAR string or a file path on disk.
fn read_inline_or_file(spec: &str, kind_label: &str) -> Result<String> {
    let trimmed = spec.trim();
    if trimmed.contains('\n') || trimmed.starts_with('{') || trimmed.starts_with('[') {
        return Ok(spec.to_string());
    }

    let path = Path::new(trimmed);
    if path.is_file() {
        return std::fs::read_to_string(path).map_err(|e| {
            Error::from_reason(format!("Failed to read {kind_label} file `{trimmed}`: {e}"))
        });
    }

    let looks_like_path = path.extension().and_then(|e| e.to_str()).is_some_and(|ext| {
        matches!(
            ext.to_ascii_lowercase().as_str(),
            "yaml" | "yml" | "json" | "graphql" | "gql" | "sdl" | "har"
        )
    }) || trimmed.contains('/')
        || trimmed.contains('\\');

    if looks_like_path {
        return Err(Error::from_reason(format!(
            "{kind_label} file not found: `{trimmed}`"
        )));
    }

    Ok(spec.to_string())
}

fn attach_specs<'a>(
    mut verifier: Verifier<'a>,
    opts: &CheckOptionsDto,
) -> Result<Verifier<'a>> {
    if let Some(ref specs) = opts.openapi {
        for spec in specs {
            let content = read_inline_or_file(spec, "OpenAPI")?;
            verifier = verifier
                .with_openapi_str(&content)
                .map_err(|e| Error::from_reason(format!("Invalid OpenAPI specification: {e}")))?;
        }
    }

    if let Some(ref manifests) = opts.mcp_manifest {
        for spec in manifests {
            let content = read_inline_or_file(spec, "MCP manifest")?;
            verifier = verifier
                .with_mcp_manifest_str(&content)
                .map_err(|e| Error::from_reason(format!("Invalid MCP manifest: {e}")))?;
        }
    }

    if let Some(ref schemas) = opts.graphql {
        for spec in schemas {
            let content = read_inline_or_file(spec, "GraphQL SDL")?;
            verifier = verifier
                .with_graphql_sdl_str(&content)
                .map_err(|e| Error::from_reason(format!("Invalid GraphQL SDL: {e}")))?;
        }
    }

    Ok(verifier)
}

fn build_report_payload(
    report: CheckReport,
    registry: &MockRegistry,
    collection_configs: &[MockCollectionConfig],
    opts: &CheckOptionsDto,
) -> Result<String> {
    let ok = report.is_ok();

    let text = if opts.include_text.unwrap_or(false) {
        Some(report.render_text())
    } else {
        None
    };

    let sarif = if opts.include_sarif.unwrap_or(false) {
        let sarif_str = report
            .to_sarif_json()
            .map_err(|e| Error::from_reason(format!("Failed to render SARIF report: {e}")))?;
        let sarif_val: serde_json::Value = serde_json::from_str(&sarif_str)
            .map_err(|e| Error::from_reason(format!("Failed to parse rendered SARIF JSON: {e}")))?;
        Some(sarif_val)
    } else {
        None
    };

    let repro = if let Some(ref fmt_str) = opts.export_repro {
        let format = parse_repro_format(fmt_str)?;
        Some(export_repro(&report, format, opts.base_url.as_deref()))
    } else {
        None
    };

    let quint = if opts.export_quint.unwrap_or(false) {
        let model = TefsmModel::from_registry(registry, collection_configs);
        Some(export_quint_model(&model))
    } else {
        None
    };

    let payload = CheckReportPayload {
        ok,
        proved_count: report.proved_count,
        violated_count: report.violated_count,
        bounded_ok_count: report.bounded_ok_count,
        unchecked_count: report.unchecked_count,
        elapsed_ms: report.elapsed_ms,
        summary_counts: report.summary_counts,
        findings: report.findings,
        text,
        sarif,
        repro,
        quint,
    };

    serde_json::to_string(&payload)
        .map_err(|e| Error::from_reason(format!("Failed to serialize check report: {e}")))
}

/// Run formal verification directly against an existing [`MockRegistry`].
///
/// When `include_global_state` is `false`, mocks are copied into an isolated
/// registry before verification so process-global schemas/machines loaded by
/// other `FerrimockServer` instances in the same test runner cannot leak into
/// this server's report.
pub(crate) fn check_registry(
    registry: &MockRegistry,
    include_global_state: bool,
    options_json: Option<String>,
) -> Result<String> {
    let opts: CheckOptionsDto = match options_json {
        Some(ref raw) if !raw.trim().is_empty() => serde_json::from_str(raw)
            .map_err(|e| Error::from_reason(format!("Invalid check options JSON: {e}")))?,
        _ => CheckOptionsDto::default(),
    };

    let config = build_check_config(&opts)?;

    if include_global_state {
        let verifier = attach_specs(Verifier::new(registry).with_config(config), &opts)?;
        let report = verifier.run();
        return build_report_payload(report, registry, &[], &opts);
    }

    let isolated = MockRegistry::isolated();
    for mock in registry.get_all_mocks_in_registration_order() {
        isolated.add_mock((*mock).clone());
    }
    let verifier = attach_specs(Verifier::new(&isolated).with_config(config), &opts)?;
    let report = verifier.run();
    build_report_payload(report, &isolated, &[], &opts)
}

async fn load_directory_collections(dir: &Path) -> Result<Vec<MockCollectionConfig>> {
    let mut entries = tokio::fs::read_dir(dir).await.map_err(|e| {
        Error::from_reason(format!("Failed to read directory `{}`: {e}", dir.display()))
    })?;

    let mut files = Vec::new();
    while let Some(entry) = entries.next_entry().await.map_err(|e| {
        Error::from_reason(format!(
            "Failed to read directory entry in `{}`: {e}",
            dir.display()
        ))
    })? {
        let path = entry.path();
        if path.is_file()
            && let Some(ext) = path.extension().and_then(|s| s.to_str())
            && matches!(ext.to_ascii_lowercase().as_str(), "yaml" | "yml" | "json")
        {
            files.push(path);
        }
    }
    files.sort();

    let mut collections = Vec::new();
    for path in files {
        if let Ok(collection) = MockCollectionConfig::from_file(&path).await
            && collection.enabled
        {
            collections.push(collection);
        }
    }
    Ok(collections)
}

async fn load_single_file(
    registry: &MockRegistry,
    path: &Path,
    collections: &mut Vec<MockCollectionConfig>,
) -> Result<()> {
    if !path.is_file() {
        return Err(Error::from_reason(format!(
            "Mock file not found: `{}`",
            path.display()
        )));
    }

    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();

    if ext == "har" {
        let loader = HarLoader::new();
        let mock_configs = loader
            .load_from_file(path)
            .await
            .map_err(|e| Error::from_reason(format!("Failed to load HAR file: {e}")))?;
        for cfg in mock_configs {
            let mock_def = cfg
                .into_mock_definition()
                .await
                .map_err(|e| Error::from_reason(format!("Failed to create mock from HAR: {e}")))?;
            registry.add_mock(mock_def);
        }
    } else {
        registry
            .load_collection_file(path)
            .await
            .map_err(|e| Error::from_reason(format!("Failed to load mock file: {e}")))?;
        if let Ok(collection) = MockCollectionConfig::from_file(path).await
            && collection.enabled
        {
            collections.push(collection);
        }
    }

    Ok(())
}

/// Formally verify declarative mock directories/files or offline HAR traces.
///
/// Accepts a JSON-serialized options object and returns a JSON-serialized `CheckReport`.
#[napi]
pub async fn check_mocks(options_json: String) -> Result<String> {
    let opts: ServiceCheckOptionsDto = if options_json.trim().is_empty() {
        ServiceCheckOptionsDto::default()
    } else {
        serde_json::from_str(&options_json)
            .map_err(|e| Error::from_reason(format!("Invalid check options JSON: {e}")))?
    };

    let registry = MockRegistry::isolated();
    let mut collection_configs: Vec<MockCollectionConfig> = Vec::new();

    if let Some(ref dir_str) = opts.dir {
        let dir_path = Path::new(dir_str);
        if !dir_path.is_dir() {
            return Err(Error::from_reason(format!(
                "Mock directory not found or not a directory: `{dir_str}`"
            )));
        }
        registry
            .load_from_directory_with(dir_path, DirLoadOptions { load_scripts: false })
            .await
            .map_err(|e| Error::from_reason(format!("Failed to load mocks from `{dir_str}`: {e}")))?;
        let dir_collections = load_directory_collections(dir_path).await?;
        collection_configs.extend(dir_collections);
    }

    if let Some(ref file_str) = opts.file {
        load_single_file(&registry, Path::new(file_str), &mut collection_configs).await?;
    }

    let config = build_check_config(&opts.common)?;

    if let Some(ref trace_spec) = opts.trace {
        let har_json = read_inline_or_file(trace_spec, "HAR trace")?;

        let mut openapi_tables: Vec<Arc<OperationTable>> = Vec::new();
        if let Some(ref specs) = opts.common.openapi {
            for spec in specs {
                let content = read_inline_or_file(spec, "OpenAPI")?;
                let (table, _) = parse_openapi(&content).map_err(|e| {
                    Error::from_reason(format!("Invalid OpenAPI specification: {e}"))
                })?;
                openapi_tables.push(Arc::new(table));
            }
        }

        let mut extra_invariants: Vec<InvariantConfig> = Vec::new();
        for col in &collection_configs {
            extra_invariants.extend(col.invariants.iter().cloned());
        }
        if extra_invariants.is_empty() {
            extra_invariants.extend(registry.invariants());
        }

        let report = check_har_trace(
            &har_json,
            &registry,
            &openapi_tables,
            &extra_invariants,
            &config,
        );
        return build_report_payload(report, &registry, &collection_configs, &opts.common);
    }

    let mut verifier = attach_specs(Verifier::new(&registry).with_config(config), &opts.common)?;
    for collection in &collection_configs {
        verifier = verifier.with_collection_config(collection.clone());
    }

    let report = verifier.run();
    build_report_payload(report, &registry, &collection_configs, &opts.common)
}
