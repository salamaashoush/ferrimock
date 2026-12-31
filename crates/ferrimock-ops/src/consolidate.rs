use std::path::{Path, PathBuf};

use anyhow::Context as _;
use ferrimock::config::MockCollectionConfig;
use ferrimock::consolidator::{
    ConsolidationStats, ConsolidatorOptions, DeclarativeProfile, FidelityOptions, FidelityReport,
    MockConsolidator,
};

use crate::har::serialized;

/// How to merge the repeated requests of a recording into patterns.
#[derive(Debug, Clone)]
pub struct Consolidate {
    pub input: String,
    pub output: String,
    /// `json` or `yaml`.
    pub format: String,
    /// How many requests have to be alike to become a pattern.
    pub min_pattern: usize,
    pub enable_templates: bool,
    pub generalize: bool,
    /// A recording to replay against the result.
    pub verify: Option<String>,
    /// Goes before `profile_path`.
    pub profile: Option<DeclarativeProfile>,
    pub profile_path: Option<PathBuf>,
}

impl Default for Consolidate {
    fn default() -> Self {
        Self {
            input: String::new(),
            output: String::new(),
            format: "json".to_string(),
            min_pattern: 3,
            enable_templates: true,
            generalize: false,
            verify: None,
            profile: None,
            profile_path: None,
        }
    }
}

/// What [`consolidate`] wrote, and what it cost.
#[derive(Debug, Clone)]
pub struct Consolidated {
    pub collection: MockCollectionConfig,
    pub stats: ConsolidationStats,
    /// How the result answers the recording it was verified with. The stats mean
    /// nothing without it: one mock for everything would be the best reduction.
    pub fidelity: Option<FidelityReport>,
}

/// Consolidate a mock file and write the result.
///
/// # Errors
/// When the mocks, the profile or the recording do not load.
pub async fn consolidate(options: Consolidate) -> anyhow::Result<Consolidated> {
    let profile = if let Some(inline) = options.profile {
        inline
            .validate()
            .context("Invalid declarative consolidation profile")?;
        inline.into_profile()
    } else if let Some(path) = &options.profile_path {
        DeclarativeProfile::from_file(path)
            .await
            .with_context(|| format!("Failed to load consolidation profile {}", path.display()))?
            .into_profile()
    } else {
        ferrimock::profile::default_profile()
    };
    let mut consolidator = MockConsolidator::with_options(ConsolidatorOptions {
        enable_consolidation: true,
        enable_templates: options.enable_templates,
        min_pattern_threshold: options.min_pattern,
        generalize: options.generalize,
        enable_stateful_pagination: true,
        profile,
        ..ConsolidatorOptions::default()
    });
    let collection = MockCollectionConfig::from_file(PathBuf::from(&options.input))
        .await
        .context("Failed to load mock collection")?;

    let (collection, fidelity) = match &options.verify {
        None => (
            consolidator
                .consolidate(collection)
                .context("Failed to consolidate mocks")?,
            None,
        ),
        Some(recording) => {
            let interactions = ferrimock::recorder::load_interactions(recording)
                .await
                .with_context(|| format!("Failed to load recording {recording}"))?;
            let replay = FidelityOptions {
                base_dir: Path::new(&options.input).parent().map(Path::to_path_buf),
                // Nothing else is serving mocks in this process, so pagination
                // counters left over from a previous run would only skew the
                // comparison.
                reset_persistence: true,
                ..FidelityOptions::default()
            };
            let (collection, report) = consolidator
                .consolidate_verified(&interactions, collection, &replay)
                .await
                .context("Failed to consolidate and verify mocks")?;
            (collection, Some(report))
        }
    };
    tokio::fs::write(&options.output, serialized(&collection, &options.format)?).await?;
    Ok(Consolidated {
        collection,
        stats: consolidator.stats().clone(),
        fidelity,
    })
}
