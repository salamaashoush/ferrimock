//! Smart consolidation engine for recorded mocks
//!
//! This module provides intelligent consolidation of recorded mock interactions
//! to dramatically reduce file size while maintaining behavioral accuracy.

pub mod analysis;
pub mod fidelity;
pub mod merge;
pub mod pattern;
pub mod provenance;
pub mod shape;

pub use crate::profile::{
    CompositeProfile, ConsolidationProfile, DeclarativeConsolidationProfile, DeclarativeProfile,
    DefaultProfile, PaginationDialect, Placeholder, PlaceholderRule, SegmentContext,
};
pub use fidelity::{FidelityOptions, FidelityReport, FidelityScore};
pub use merge::{MergeCandidate, MergeScorer, SizeThreshold};
pub use provenance::Provenance;

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::string_slice,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::needless_collect
)]
mod tests;

use crate::Result;
use crate::codegen::TemplateGenerator;
use crate::config::{GraphQLMatchConfig, MockCollectionConfig, MockConfig, ReturnConfig};
use crate::error::Context;
use crate::recorder::RecordedInteraction;
use analysis::{ResponseAnalysis, ResponseAnalyzer};
use pattern::PatternDetector;
use rustc_hash::FxHashMap;
use serde_json::Value as JsonValue;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;

/// Minimum number of independent request groups before fanning out across
/// scoped worker threads. Below this threshold sequential execution avoids
/// thread-spawn overhead.
const PARALLEL_GROUP_THRESHOLD: usize = 8;

/// Per-group consolidation result collected independently and merged in
/// deterministic group-index order.
#[derive(Default)]
struct GroupOutcome {
    mocks: Vec<MockConfig>,
    provenance: Provenance,
    duplicates_removed: usize,
    patterns_detected: usize,
    templates_created: usize,
}

impl GroupOutcome {
    fn record_identity_lineage(&mut self, group: &[MockConfig]) {
        for mock in group {
            self.provenance.record_identity(mock.id.clone());
        }
    }

    fn record_group_lineage(&mut self, consolidated_id: &str, group: &[MockConfig]) {
        self.provenance
            .record(consolidated_id, group.iter().map(|mock| mock.id.clone()));
    }
}

/// The parameters that each request for a path came with.
struct AskedWith {
    parameters: Vec<String>,
    by_mock: FxHashMap<lean_string::LeanString, Vec<String>>,
}

impl AskedWith {
    fn of(group: &[MockConfig]) -> Self {
        let names = |mock: &MockConfig| {
            let query = MockConsolidator::query_of(mock);
            let lasting = query
                .into_iter()
                .filter(|(name, value)| !pattern::is_volatile_parameter(name, value));
            let mut names: Vec<String> = lasting.map(|(name, _)| name).collect();
            names.sort_unstable();
            names.dedup();
            names
        };
        let by_mock: FxHashMap<_, _> = group
            .iter()
            .map(|mock| (mock.id.clone(), names(mock)))
            .collect();
        let mut parameters: Vec<String> = by_mock.values().flatten().cloned().collect();
        parameters.sort_unstable();
        parameters.dedup();
        Self {
            parameters,
            by_mock,
        }
    }

    /// Keep the answers to `/items` and to `/items?page=2` apart, where both were
    /// recorded: a URL without a query takes one that has a query as well.
    ///
    /// What was recorded for the bare path is for requests that ask for no more than
    /// that. What stands for several pages is for one that asks for a page.
    fn pin(&self, provenance: &Provenance, mocks: &mut [MockConfig]) {
        let is_mixed = self.by_mock.values().any(Vec::is_empty) && !self.parameters.is_empty();
        if !is_mixed {
            return;
        }
        for mock in mocks {
            let own = [mock.id.clone()];
            let origins = match provenance.origins(&mock.id) {
                [] => &own[..],
                origins => origins,
            };
            let asked: Vec<&Vec<String>> = origins
                .iter()
                .filter_map(|origin| self.by_mock.get(origin))
                .collect();
            let is_bare = asked.iter().all(|names| names.is_empty());
            let in_all = |name: &&String| asked.iter().all(|names| names.contains(*name));
            let common = self.parameters.iter().find(in_all);
            let Some(known) = mock.match_config.as_mut() else {
                continue;
            };
            let has_query = known
                .urls
                .iter()
                .chain(&known.url)
                .any(|url| url.contains('?'));
            if asked.is_empty() || has_query {
                continue;
            }
            if is_bare {
                for name in &self.parameters {
                    known
                        .query
                        .entry(name.clone())
                        .or_insert_with(|| "!".to_owned());
                }
            } else if let Some(name) = common.filter(|_| known.query.is_empty()) {
                known.query.insert(name.clone(), "?".to_owned());
            }
        }
    }
}

/// Consolidation statistics
#[derive(Debug, Clone)]
pub struct ConsolidationStats {
    pub original_count: usize,
    pub consolidated_count: usize,
    pub reduction_ratio: f64,
    pub patterns_detected: usize,
    pub duplicates_removed: usize,
    pub templates_created: usize,
}

/// Consolidator configuration options
#[derive(Clone)]
pub struct ConsolidatorOptions {
    /// Enable pattern consolidation
    pub enable_consolidation: bool,
    /// Enable template extraction for variable responses
    pub enable_templates: bool,
    /// Minimum number of similar requests to form a pattern
    pub min_pattern_threshold: usize,
    /// Read a value seen once as evidence of what it is, rather than as a
    /// constant.
    ///
    /// Off, a lone recording is reproduced exactly: a value agrees with itself,
    /// so every field reads as fixed and the mock answers the one request it was
    /// recorded at. On, each value is asked what it is, the path is widened
    /// where a segment reads as an identifier, and the result is a template that
    /// answers the whole family of requests -- at the cost of no longer
    /// reproducing the recording verbatim.
    pub generalize: bool,
    /// Enable stateful pagination using persistent storage
    pub enable_stateful_pagination: bool,
    /// Template for storage key pattern (e.g., "api.{path}.total")
    pub pagination_storage_key_template: String,
    /// Domain knowledge consulted ahead of the built-in heuristics.
    ///
    /// Defaults to [`crate::profile::DefaultProfile`], which declines every
    /// domain question and leaves the built-ins in charge.
    pub profile: Arc<dyn ConsolidationProfile>,
    /// Consulted ahead of `min_pattern_threshold` to decide whether a group
    /// merges.
    ///
    /// Defaults to [`merge::SizeThreshold`], which is `min_pattern_threshold`
    /// itself; a scorer that declines leaves that rule in charge.
    pub merge_scorer: Option<Arc<dyn MergeScorer>>,
    /// How sure a scorer has to be before a group is merged.
    pub merge_confidence: f64,
}

impl std::fmt::Debug for ConsolidatorOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConsolidatorOptions")
            .field("enable_consolidation", &self.enable_consolidation)
            .field("enable_templates", &self.enable_templates)
            .field("min_pattern_threshold", &self.min_pattern_threshold)
            .field("generalize", &self.generalize)
            .field(
                "enable_stateful_pagination",
                &self.enable_stateful_pagination,
            )
            .field(
                "pagination_storage_key_template",
                &self.pagination_storage_key_template,
            )
            .field("profile", &self.profile.name())
            .field(
                "merge_scorer",
                &self.merge_scorer.as_ref().map(|scorer| scorer.name()),
            )
            .field("merge_confidence", &self.merge_confidence)
            .finish()
    }
}

impl Default for ConsolidatorOptions {
    fn default() -> Self {
        Self {
            enable_consolidation: true,
            enable_templates: true,
            min_pattern_threshold: 3,
            generalize: false,
            enable_stateful_pagination: true,
            pagination_storage_key_template: "api.{path}.total".to_string(),
            profile: crate::profile::default_profile(),
            merge_scorer: None,
            merge_confidence: 0.5,
        }
    }
}

/// Main consolidation engine
pub struct MockConsolidator {
    options: ConsolidatorOptions,
    stats: ConsolidationStats,
    provenance: Provenance,
    pattern_detector: PatternDetector,
    response_analyzer: ResponseAnalyzer,
    template_generator: TemplateGenerator,
}

impl MockConsolidator {
    /// Create a new consolidator with default options
    pub fn new() -> Self {
        Self::with_options(ConsolidatorOptions::default())
    }

    /// Create a new consolidator with custom options
    pub fn with_options(options: ConsolidatorOptions) -> Self {
        let generalize = options.generalize;
        let response_analyzer = ResponseAnalyzer::with_profile(
            options.enable_stateful_pagination,
            Arc::clone(&options.profile),
        )
        .generalizing(generalize);
        let pattern_detector =
            PatternDetector::with_profile(Arc::clone(&options.profile)).generalizing(generalize);
        let template_generator =
            TemplateGenerator::new(options.pagination_storage_key_template.clone());

        Self {
            options,
            stats: ConsolidationStats {
                original_count: 0,
                consolidated_count: 0,
                reduction_ratio: 0.0,
                patterns_detected: 0,
                duplicates_removed: 0,
                templates_created: 0,
            },
            provenance: Provenance::new(),
            pattern_detector,
            response_analyzer,
            template_generator,
        }
    }

    /// Consolidate a mock collection from file
    pub async fn consolidate_file(
        &mut self,
        input_path: impl AsRef<Path>,
    ) -> Result<MockCollectionConfig> {
        let path_buf = PathBuf::from(input_path.as_ref());
        let collection = MockCollectionConfig::from_file(path_buf)
            .await
            .context("Failed to load mock collection")?;

        self.consolidate(collection)
    }

    /// Parse and consolidate a HAR archive directly from an in-memory string
    /// without writing temporary files to disk.
    pub async fn consolidate_har_str(
        &mut self,
        har: &str,
        options: crate::config::HarLoadOptions,
    ) -> Result<MockCollectionConfig> {
        let loader = crate::config::HarLoader::with_options(options);
        let mocks = loader.load_from_str(har).await?;
        let collection = MockCollectionConfig {
            name: Some("Consolidated HAR".to_string()),
            description: Some("Generated from in-memory HAR archive".to_string()),
            enabled: true,
            vars: None,
            mocks,
            world: None,
            machines: None,
            chaos: None,
            invariants: Vec::new(),
            conformance: std::collections::BTreeMap::new(),
        };
        self.consolidate(collection)
    }

    /// Consolidate a mock collection in memory
    #[allow(clippy::cast_precision_loss)] // Mock counts are small enough for f64 to be exact
    pub fn consolidate(
        &mut self,
        mut collection: MockCollectionConfig,
    ) -> Result<MockCollectionConfig> {
        self.stats.original_count = collection.mocks.len();
        self.provenance = Provenance::new();

        // Apply profile redaction hooks before analysis or template emission so
        // credentials and sensitive fields never leak into consolidated mocks.
        redact_mocks(self.options.profile.as_ref(), &mut collection.mocks);

        tracing::debug!(
            mocks = self.stats.original_count,
            "analyzing mocks for consolidation"
        );

        // Partition MCP mocks (recognized by `match.mcp` or GET/DELETE on an MCP endpoint),
        // non-MCP streaming mocks (ws/sse), and regular HTTP/GraphQL mocks.
        let (mcp_mocks, non_mcp_mocks) = Self::partition_mcp_mocks(collection.mocks);

        // Streaming mocks (ws/sse) have no consolidatable response shape;
        // pass them through untouched.
        let (streaming_mocks, http_mocks): (Vec<_>, Vec<_>) = non_mcp_mocks
            .into_iter()
            .partition(|m| m.sse.is_some() || m.ws.is_some());

        let groups = self.pattern_detector.group_similar_mocks_owned(http_mocks);
        let groups = if self.options.enable_consolidation {
            PatternDetector::join_named(groups, self.options.min_pattern_threshold)
        } else {
            groups
        };
        let group_count = groups.len();
        tracing::debug!(groups = group_count, "grouped into request patterns");

        let outcomes = self.process_all_groups(groups)?;

        let mut consolidated_mocks = Vec::new();
        if !mcp_mocks.is_empty() {
            let mcp_outcome = self.consolidate_mcp_mocks(mcp_mocks);
            self.stats.duplicates_removed += mcp_outcome.duplicates_removed;
            self.stats.patterns_detected += mcp_outcome.patterns_detected;
            self.stats.templates_created += mcp_outcome.templates_created;
            for (consolidated_id, origins) in mcp_outcome.provenance.entries() {
                self.provenance
                    .record(consolidated_id.clone(), origins.iter().cloned());
            }
            consolidated_mocks.extend(mcp_outcome.mocks);
        }
        for outcome in outcomes {
            self.stats.duplicates_removed += outcome.duplicates_removed;
            self.stats.patterns_detected += outcome.patterns_detected;
            self.stats.templates_created += outcome.templates_created;
            for (consolidated_id, origins) in outcome.provenance.entries() {
                self.provenance
                    .record(consolidated_id.clone(), origins.iter().cloned());
            }
            consolidated_mocks.extend(outcome.mocks);
        }
        for mock in &streaming_mocks {
            self.provenance.record_identity(mock.id.clone());
        }
        consolidated_mocks.extend(streaming_mocks);
        Self::rank_by_specificity(&mut consolidated_mocks);

        self.stats.consolidated_count = consolidated_mocks.len();
        self.stats.reduction_ratio =
            1.0 - (self.stats.consolidated_count as f64 / self.stats.original_count.max(1) as f64);

        let consolidated_name = collection
            .name
            .map(|n| format!("{n} (Consolidated)"))
            .or_else(|| Some("Consolidated Mocks".to_string()));

        Ok(MockCollectionConfig {
            name: consolidated_name,
            description: Some(format!(
                "Consolidated from {} mocks. Reduction: {:.1}%",
                self.stats.original_count,
                self.stats.reduction_ratio * 100.0
            )),
            enabled: collection.enabled,
            vars: None,
            mocks: consolidated_mocks,
            world: None,
            machines: None,
            chaos: collection.chaos,
            invariants: collection.invariants,
            conformance: collection.conformance,
        })
    }

    /// Process all request groups, fanning out via `std::thread::scope` when
    /// there are at least `PARALLEL_GROUP_THRESHOLD` groups, and returning
    /// per-group outcomes in deterministic original group-index order.
    fn process_all_groups(&self, groups: Vec<Vec<MockConfig>>) -> Result<Vec<GroupOutcome>> {
        let group_count = groups.len();
        let worker_count = if group_count >= PARALLEL_GROUP_THRESHOLD {
            std::thread::available_parallelism()
                .map_or(4, std::num::NonZeroUsize::get)
                .min(group_count)
        } else {
            1
        };

        if worker_count <= 1 {
            let mut outcomes = Vec::with_capacity(group_count);
            for (group_id, group) in groups.into_iter().enumerate() {
                outcomes.push(self.process_mock_group(group_id, group)?);
            }
            return Ok(outcomes);
        }

        let work = parking_lot::Mutex::new(groups.into_iter().enumerate());
        let mut indexed: Vec<(usize, Result<GroupOutcome>)> = Vec::with_capacity(group_count);

        std::thread::scope(|scope| {
            let mut handles = Vec::with_capacity(worker_count);
            for _ in 0..worker_count {
                handles.push(scope.spawn(|| {
                    let mut local = Vec::new();
                    loop {
                        let next = work.lock().next();
                        let Some((group_id, group)) = next else {
                            break;
                        };
                        local.push((group_id, self.process_mock_group(group_id, group)));
                    }
                    local
                }));
            }

            for handle in handles {
                if let Ok(local) = handle.join() {
                    indexed.extend(local);
                }
            }
        });

        // Restore deterministic original group index order before merging.
        indexed.sort_by_key(|(group_id, _)| *group_id);
        let mut outcomes = Vec::with_capacity(indexed.len());
        for (_, result) in indexed {
            outcomes.push(result?);
        }
        Ok(outcomes)
    }

    /// Process a group of similar mocks using generic data-driven algorithm
    fn process_mock_group(&self, group_id: usize, group: Vec<MockConfig>) -> Result<GroupOutcome> {
        let mut outcome = GroupOutcome::default();

        // A lone recording is kept as it was unless it is to be generalized, in
        // which case it goes through the same analysis as any other group and
        // comes back as a template.
        if group.len() == 1 && !self.options.generalize {
            outcome.record_identity_lineage(&group);
            outcome.mocks = group;
            return Ok(outcome);
        }

        tracing::debug!(group = group_id, mocks = group.len(), "processing group");

        if PatternDetector::are_duplicates(&group) {
            outcome.duplicates_removed += group.len().saturating_sub(1);
            outcome.patterns_detected += 1;
            tracing::debug!(
                group = group_id,
                removed = group.len().saturating_sub(1),
                "removed duplicate mocks"
            );
            if let Some(first) = group.first() {
                outcome.record_group_lineage(&first.id, &group);
            }
            if let Some(mut survivor) = group.into_iter().next() {
                // The survivor now answers for all of them, so it must not retire
                // after the first.
                survivor.once = false;
                outcome.mocks = vec![survivor];
            }
            return Ok(outcome);
        }

        if !self.options.enable_consolidation {
            tracing::debug!(group = group_id, "consolidation disabled, keeping separate");
            outcome.record_identity_lineage(&group);
            outcome.mocks = group;
            return Ok(outcome);
        }

        let asked = AskedWith::of(&group);
        let (conversations, group) = Self::take_conversations(group);
        if conversations.is_empty() {
            outcome.mocks = self.process_alike(group_id, group, &asked, &mut outcome)?;
            return Ok(outcome);
        }
        let mut consolidated = match group.len() {
            0 => Vec::new(),
            1 if !self.options.generalize => {
                outcome.record_identity_lineage(&group);
                group
            }
            _ => self.process_alike(group_id, group, &asked, &mut outcome)?,
        };
        for conversation in conversations {
            let mut chain = self.process_conversation(conversation, &mut outcome)?;
            // It says more than a pattern for its URL does.
            let floor = consolidated.iter().map(|mock| mock.priority).max();
            for mock in &mut chain {
                mock.priority = mock
                    .priority
                    .max(floor.map_or(0, |floor| floor.saturating_add(1)));
            }
            consolidated.extend(chain);
        }
        asked.pin(&outcome.provenance, &mut consolidated);
        outcome.mocks = consolidated;
        Ok(outcome)
    }

    /// Take out the requests that were made again and got another kind of answer: a job
    /// that is pending and then done, a file that is missing until it is uploaded. What
    /// matters of those is the order.
    ///
    /// One whose answers only differ in their values is no conversation, as a clock is
    /// not: a template says that better than all it ever said.
    #[allow(clippy::type_complexity)]
    fn take_conversations(group: Vec<MockConfig>) -> (Vec<Vec<Vec<MockConfig>>>, Vec<MockConfig>) {
        /// One that never settles is not kept turn by turn.
        const MOST_TURNS: usize = 32;

        if !group.iter().any(|mock| mock.once) {
            return (Vec::new(), group);
        }
        let mut order: Vec<String> = Vec::new();
        let mut asked: FxHashMap<String, Vec<MockConfig>> = FxHashMap::default();
        for mock in group {
            let signature = Self::matcher_signature(&mock);
            let known = asked.entry(signature.clone()).or_default();
            if known.is_empty() {
                order.push(signature);
            }
            known.push(mock);
        }
        let (mut conversations, mut rest) = (Vec::new(), Vec::new());
        for signature in order {
            let members = asked.remove(&signature).unwrap_or_default();
            let mut turns: Vec<Vec<MockConfig>> = Vec::new();
            for mock in &members {
                match turns.last_mut() {
                    Some(turn)
                        if turn
                            .first()
                            .is_some_and(|first| shape::responses_compatible(first, mock)) =>
                    {
                        turn.push(mock.clone());
                    }
                    _ => turns.push(vec![mock.clone()]),
                }
            }
            if (2..=MOST_TURNS).contains(&turns.len()) {
                conversations.push(turns);
            } else {
                rest.extend(members);
            }
        }
        (conversations, rest)
    }

    /// Each turn answers as often as it did, and the last from then on.
    fn process_conversation(
        &self,
        turns: Vec<Vec<MockConfig>>,
        outcome: &mut GroupOutcome,
    ) -> Result<Vec<MockConfig>> {
        let last = turns.len().saturating_sub(1);
        let mut chain = Vec::new();
        for (at, turn) in turns.into_iter().enumerate() {
            let asked = u32::try_from(turn.len()).unwrap_or(u32::MAX);
            let is_alike = PatternDetector::are_duplicates(&turn);
            let mut answers = if is_alike && turn.len() > 1 {
                outcome.duplicates_removed += turn.len() - 1;
                if let Some(first) = turn.first() {
                    outcome.record_group_lineage(&first.id, &turn);
                }
                turn.into_iter().take(1).collect()
            } else {
                let partition = shape::PartitionedGroup::of(turn);
                self.process_partition(partition, outcome)?
            };
            // More than one are what was recorded, each of which knows when to retire.
            if let [answer] = answers.as_mut_slice() {
                answer.once = at < last && asked == 1;
                answer.times = (at < last && asked > 1).then_some(asked);
            }
            chain.extend(answers);
        }
        Ok(chain)
    }

    /// Consolidate requests that are alike, whose order does not matter.
    fn process_alike(
        &self,
        group_id: usize,
        group: Vec<MockConfig>,
        asked: &AskedWith,
        outcome: &mut GroupOutcome,
    ) -> Result<Vec<MockConfig>> {
        // Requests that look alike can still have answered very differently --
        // a 404 among the 200s, a payload carrying a field the others lack.
        // Templating those together makes a mock that is wrong for every member,
        // so split on what was answered before deciding what to merge.
        let partitions = shape::partition_by_response_owned(group);
        if partitions.len() > 1 {
            tracing::debug!(
                group = group_id,
                shapes = partitions.len(),
                sizes = ?partitions.iter().map(|p| p.mocks.len()).collect::<Vec<_>>(),
                "split group by response shape"
            );
        }

        let mut consolidated: Vec<MockConfig> = Vec::new();

        // Partitions arrive largest first, so each one is at least as specific as
        // the last. Giving every later partition a strictly higher priority makes
        // that specificity binding: a lone 404 outranks the `{id}` pattern that
        // would otherwise swallow it, and a rarer response shape is never
        // shadowed by the common one it was split out of.
        // By the URL and by everything else that was pinned, such as a part of the body.
        let asked_for: Vec<Vec<(String, String)>> = partitions
            .iter()
            .map(|partition| {
                let asked = |mock| (pattern::request_url(mock), Self::matcher_signature(mock));
                partition.mocks.iter().map(asked).collect()
            })
            .collect();
        for (at, partition) in partitions.into_iter().enumerate() {
            let mut others = asked_for
                .iter()
                .enumerate()
                .filter(|(other, _)| *other != at);
            let is_first = consolidated.is_empty();
            let covers_others = !is_first && {
                let pattern = self
                    .pattern_detector
                    .generate_smart_url_pattern(&partition.mocks);
                others.any(|(_, urls)| {
                    urls.iter().any(|(url, signature)| {
                        let is_own = |own: &Vec<(String, String)>| {
                            own.iter().any(|(_, known)| known == signature)
                        };
                        Self::covers(&pattern, url) && !asked_for.get(at).is_some_and(is_own)
                    })
                })
            };
            let mut processed = if covers_others {
                Self::keep_exact(partition.mocks, outcome)
            } else {
                self.process_partition(partition, outcome)?
            };
            if let Some(floor) = consolidated.iter().map(|mock| mock.priority).max() {
                for mock in &mut processed {
                    if mock.priority <= floor {
                        mock.priority = floor.saturating_add(1);
                    }
                }
            }
            consolidated.extend(processed);
        }

        // Before that, as what is told apart by it is not the same request.
        asked.pin(&outcome.provenance, &mut consolidated);
        Self::sequence_identical_matchers(&outcome.provenance, &mut consolidated);
        Ok(consolidated)
    }

    /// Whether a mock for `pattern` takes a request for `url`.
    fn covers(pattern: &str, url: &str) -> bool {
        let (path, query) = url.split_once('?').unwrap_or((url, ""));
        let (known, pinned) = pattern.split_once('?').unwrap_or((pattern, ""));
        let mut parts = path.split('/');
        let fits = known.split('/').all(|known| {
            parts
                .next()
                .is_some_and(|part| known.starts_with('{') || known == part)
        });
        fits && parts.next().is_none() && (pinned.is_empty() || pinned == query)
    }

    /// The recorded mocks as they are, but one for a request that was made several times.
    ///
    /// For a kind of answer that is not the usual one of its endpoint. That three users
    /// are missing does not make the others go.
    fn keep_exact(group: Vec<MockConfig>, outcome: &mut GroupOutcome) -> Vec<MockConfig> {
        let mut kept: Vec<MockConfig> = Vec::new();
        let mut known: FxHashMap<String, usize> = FxHashMap::default();
        let mut origins: Vec<Vec<lean_string::LeanString>> = Vec::new();
        for mock in group {
            let signature = Self::matcher_signature(&mock);
            if let Some(&at) = known.get(&signature)
                && let (Some(first), Some(origins)) = (kept.get_mut(at), origins.get_mut(at))
                && PatternDetector::are_duplicates(&[first.clone(), mock.clone()])
            {
                origins.push(mock.id);
                first.once = false;
                outcome.duplicates_removed += 1;
                continue;
            }
            known.insert(signature, kept.len());
            origins.push(vec![mock.id.clone()]);
            kept.push(mock);
        }
        for (mock, origins) in kept.iter().zip(origins) {
            outcome.provenance.record(&mock.id, origins);
        }
        kept
    }

    /// Replay partitions that match on exactly the same thing as the sequence
    /// they were recorded as.
    ///
    /// Priority encodes specificity, and that only means something when the
    /// matchers differ. One endpoint answering differently over time -- a
    /// GraphQL operation, a token endpoint, a list that grew -- produces
    /// partitions carrying an identical matcher, and raising each one above the
    /// last does not make it more specific. It makes every mock below it
    /// unreachable, so the collection answers the whole endpoint with whichever
    /// recording happened to land on top.
    ///
    /// Ties fall back to collection order, so equal priority plus `once` on all
    /// but the last replays them in turn. A mock standing in for several
    /// recordings answers for all of them and cannot retire, so it goes last
    /// and stays.
    fn sequence_identical_matchers(provenance: &Provenance, mocks: &mut [MockConfig]) {
        let mut positions: FxHashMap<String, Vec<usize>> = FxHashMap::default();
        for (index, mock) in mocks.iter().enumerate() {
            positions
                .entry(Self::matcher_signature(mock))
                .or_default()
                .push(index);
        }

        for indices in positions.values().filter(|indices| indices.len() > 1) {
            // The recording already says how a repeated request replays, in the
            // `once` flags the converter wrote. This does not second-guess that
            // -- inventing a sequence where the recording described none would
            // retire a mock that was meant to keep answering. All that is undone
            // here is the shadowing.
            //
            // Forcing a chain here was tried against a real recording and made
            // fidelity worse: lineage fell further than shape rose, because a
            // retired mock sends the next request somewhere the recording never
            // sent it.
            let mut ordered = indices.clone();
            // A mock standing in for several recordings answers for all of them
            // and cannot retire, so it is the one left holding the endpoint.
            ordered.sort_by_key(|index| {
                let stands_for_many = mocks
                    .get(*index)
                    .is_some_and(|mock| provenance.origins(&mock.id).len() > 1);
                (stands_for_many, *index)
            });

            let floor = indices
                .iter()
                .filter_map(|index| mocks.get(*index).map(|mock| mock.priority))
                .min()
                .unwrap_or_else(|| MockConfig::default().priority);

            let resequenced: Vec<MockConfig> = ordered
                .iter()
                .filter_map(|index| mocks.get(*index).cloned())
                .map(|mut mock| {
                    mock.priority = floor;
                    mock
                })
                .collect();

            // Collection order breaks the tie, so they have to sit in the order
            // they answer in. Written rather than swapped: swapping in place
            // moves entries the later indices still refer to.
            let mut slots = indices.clone();
            slots.sort_unstable();
            for (slot, mock) in slots.into_iter().zip(resequenced) {
                if let Some(target) = mocks.get_mut(slot) {
                    *target = mock;
                }
            }
        }
    }

    /// Put a URL that says more ahead of a pattern that takes it as well.
    ///
    /// Groups are made one by one, and `/users/me` is another one than
    /// `/users/{id}`. With equal priorities the pattern would answer for both.
    fn rank_by_specificity(mocks: &mut [MockConfig]) {
        /// The parts of a path, without the names of its placeholders.
        type Path = Vec<Option<String>>;

        fn paths(mock: &MockConfig) -> Vec<Path> {
            let Some(known) = mock.match_config.as_ref() else {
                return Vec::new();
            };
            let urls = known.urls.iter().chain(known.url.as_ref());
            urls.map(|url| {
                let url = url.strip_prefix("exact:").unwrap_or(url);
                let path = url.split_once('?').map_or(url, |(path, _)| path);
                path.split('/')
                    .map(|part| (!part.starts_with('{')).then(|| part.to_owned()))
                    .collect()
            })
            .collect()
        }

        fn methods(mock: &MockConfig) -> Vec<String> {
            let known = mock.match_config.as_ref();
            known.map_or_default(|known| {
                let all = known.methods.iter().chain(known.method.as_ref());
                all.map(|method| method.to_ascii_uppercase()).collect()
            })
        }

        let open = |path: &Path| path.iter().filter(|part| part.is_none()).count();
        let says_more = |narrow: &Path, broad: &Path| {
            narrow.len() == broad.len()
                && open(narrow) < open(broad)
                && narrow
                    .iter()
                    .zip(broad)
                    .all(|(narrow, broad)| broad.is_none() || narrow == broad)
        };

        let hosts: Vec<Option<String>> = mocks
            .iter()
            .map(|mock| {
                mock.match_config
                    .as_ref()
                    .and_then(|known| known.host.clone())
            })
            .collect();
        let known: Vec<(Vec<Path>, Vec<String>)> = mocks
            .iter()
            .map(|mock| (paths(mock), methods(mock)))
            .collect();
        // The widest first, so that one that is raised is raised above what is below it.
        let mut broad: Vec<(usize, &Path)> = known
            .iter()
            .enumerate()
            .flat_map(|(at, (paths, _))| paths.iter().map(move |path| (at, path)))
            .filter(|(_, path)| open(path) > 0)
            .collect();
        broad.sort_by_key(|(_, path)| std::cmp::Reverse(open(path)));

        for (at, wide) in broad {
            let Some((of_wide, floor)) = known
                .get(at)
                .map(|(_, methods)| methods)
                .zip(mocks.get(at).map(|mock| mock.priority))
            else {
                continue;
            };
            let below: Vec<usize> = known
                .iter()
                .enumerate()
                .filter(|(other, (paths, methods))| {
                    // Of two servers neither takes what is for the other.
                    let (narrow, broad) = (hosts.get(*other), hosts.get(at));
                    if let (Some(Some(narrow)), Some(Some(broad))) = (narrow, broad)
                        && narrow != broad
                    {
                        return false;
                    }
                    let is_asked_for = methods.is_empty()
                        || of_wide.is_empty()
                        || methods.iter().any(|method| of_wide.contains(method));
                    is_asked_for && paths.iter().any(|path| says_more(path, wide))
                })
                .map(|(at, _)| at)
                .collect();
            let least = below
                .iter()
                .filter_map(|&at| mocks.get(at).map(|mock| mock.priority))
                .min();
            // By the same for all of them, as they may be ranked among themselves.
            if let Some(least) = least.filter(|least| *least <= floor) {
                for at in below {
                    if let Some(mock) = mocks.get_mut(at) {
                        mock.priority = mock.priority.saturating_add(floor - least + 1);
                    }
                }
            }
        }
    }

    /// What a mock matches on, as a comparable key.
    fn matcher_signature(mock: &MockConfig) -> String {
        let Some(match_config) = mock.match_config.as_ref() else {
            return format!("none:{}", mock.id);
        };

        let mut methods = match_config.methods.clone();
        if let Some(method) = match_config.method.as_ref() {
            methods.push(method.clone());
        }
        methods.sort_unstable();

        let mut urls: Vec<String> = match_config
            .urls
            .iter()
            .chain(match_config.url.as_ref())
            // `exact:/app-api/graphql` and `/app-api/graphql` are the same URL
            // asked for two ways, and they compete for the same requests. Left
            // unnormalised they hash apart, and a templated mock standing for
            // fourteen recordings sits in its own bucket while the two exact
            // leftovers outrank it -- so the template never answers anything.
            //
            // Only an identical string collapses: a pattern with a placeholder
            // in it is a different string from any exact URL, and stays in its
            // own bucket.
            .map(|url| url.strip_prefix("exact:").unwrap_or(url).to_string())
            .collect();
        urls.sort_unstable();

        // The pinned *values* are what tell two recordings of one URL apart --
        // thirteen calls that each pin a different `$.fileIDs[0]` are thirteen
        // distinguishable mocks, not one shadowing twelve. Comparing only the
        // names would collapse them.
        let mut headers: Vec<String> = match_config
            .headers
            .iter()
            .map(|(name, condition)| format!("{name}={condition:?}"))
            .collect();
        headers.sort_unstable();
        let mut query: Vec<String> = match_config
            .query
            .iter()
            .map(|(name, value)| format!("{name}={value}"))
            .collect();
        query.sort_unstable();
        let mut body: Vec<String> = match_config
            .body
            .iter()
            .map(|(path, value)| format!("{path}={value}"))
            .collect();
        body.sort_unstable();

        let host = match_config.host.as_deref().unwrap_or_default();
        format!(
            "{host}|{methods:?}|{urls:?}|{headers:?}|{query:?}|{body:?}|{:?}|{:?}|{:?}",
            match_config.graphql, match_config.mcp, match_config.ai
        )
    }

    /// Whether a group becomes one mock or stays as it was recorded.
    ///
    /// A scorer gets the question first and may decline it; the size threshold
    /// answers whatever is left, which is every group when no scorer is set.
    fn should_merge(&self, group: &[MockConfig], parsed_bodies: &[Option<JsonValue>]) -> bool {
        if let Some(scorer) = self.options.merge_scorer.as_ref() {
            let candidate = merge::MergeCandidate::with_parsed_bodies(
                group,
                parsed_bodies,
                self.options.profile.as_ref(),
            );
            if let Some(confidence) = scorer.safe_to_merge(&candidate) {
                let merging = confidence >= self.options.merge_confidence;
                tracing::debug!(
                    mocks = group.len(),
                    scorer = scorer.name(),
                    confidence,
                    required = self.options.merge_confidence,
                    merging,
                    "merge scored"
                );
                return merging;
            }
        }

        let merging = self.options.generalize || group.len() >= self.options.min_pattern_threshold;
        if !merging {
            tracing::debug!(
                mocks = group.len(),
                threshold = self.options.min_pattern_threshold,
                "group below pattern threshold, keeping separate"
            );
        }
        merging
    }

    /// Consolidate one set of mocks that all answered the same way.
    #[allow(clippy::indexing_slicing)] // `group[0]` safe: partitions are never empty
    fn process_partition(
        &self,
        partition: shape::PartitionedGroup,
        outcome: &mut GroupOutcome,
    ) -> Result<Vec<MockConfig>> {
        let group = partition.mocks;
        let parsed_bodies = partition.parsed_bodies;

        if !self.should_merge(&group, &parsed_bodies) {
            outcome.record_identity_lineage(&group);
            return Ok(group);
        }

        let url_pattern = self.pattern_detector.generate_smart_url_pattern(&group);
        let response_analysis = self
            .response_analyzer
            .analyze_response_patterns_with_parsed(&group, &parsed_bodies, &url_pattern)?;

        // Analyze GraphQL variables if this is a GraphQL group
        let graphql_analysis = ResponseAnalyzer::analyze_graphql_variables(&group);

        if graphql_analysis.has_variables {
            tracing::debug!(
                varying = ?graphql_analysis.varying_variables,
                constant = graphql_analysis.constant_variables.len(),
                "analyzed GraphQL variables"
            );
        }

        // Two pictures and two texts have nothing in them that varies in a way a template
        // could say. Each stays the answer to its own request.
        let differs = |mock: &MockConfig| {
            let answer = |mock: &MockConfig| {
                let answer = mock.response_config.as_ref();
                answer.map(|answer| (answer.body().cloned(), answer.file_ref().cloned()))
            };
            answer(mock) != answer(&group[0])
        };
        let is_json_object = response_analysis.is_json
            && (!response_analysis.constant_fields.is_empty()
                || !response_analysis.varying_fields.is_empty());
        if !is_json_object && group.iter().any(differs) {
            outcome.record_identity_lineage(&group);
            return Ok(group);
        }

        if response_analysis.varying_fields.is_empty() {
            outcome.patterns_detected += 1;
            tracing::debug!(
                pattern = %url_pattern,
                "identical responses collapse to a single mock"
            );
            let mut consolidated = group[0].clone();
            consolidated.id = format!("{}-consolidated", group[0].id).into();
            // A mock standing in for a whole group cannot keep the first
            // member's one-shot flag: it would answer the first request and
            // leave every other member of its own group unmatched.
            consolidated.once = false;
            outcome.record_group_lineage(&consolidated.id, &group);
            if let Some(ref mut match_config) = consolidated.match_config {
                match_config.urls = vec![url_pattern];
                match_config.url = None;
            }
            Self::relax_match_to_group(&mut consolidated, &group);
            if self.options.generalize {
                Self::pin_lasting_query(&mut consolidated, &group);
            }
            Ok(vec![consolidated])
        } else if self.options.enable_templates && response_analysis.is_json {
            outcome.patterns_detected += 1;
            tracing::debug!(
                pattern = %url_pattern,
                varying_fields = response_analysis.varying_fields.len(),
                "creating smart template"
            );
            outcome.templates_created += 1;
            Ok(self.create_smart_template_mock(
                group,
                &url_pattern,
                &response_analysis,
                &graphql_analysis,
                outcome,
            ))
        } else {
            tracing::debug!(
                pattern = %url_pattern,
                "keeping mocks separate: non-JSON responses or templates disabled"
            );
            outcome.record_identity_lineage(&group);
            Ok(group)
        }
    }

    /// Pin the query parameters that say what was asked for, and drop the ones
    /// that only say when it was asked.
    ///
    /// A recorded URL carries the whole query, cache buster and all. Pinned as
    /// recorded, the mock waits for `_=1786715224166` -- a number the app
    /// regenerates on every load -- and answers nothing, however well its body
    /// is templated. What is worth keeping names a resource or narrows a search;
    /// a timestamp, a nonce and a session id name the moment.
    ///
    /// The parameters that survive move into `query`, which matches a subset, so
    /// the mock stops caring about the ones it dropped instead of demanding
    /// their absence.
    /// Only a lone recording is rewritten. A merged mock's matcher was already
    /// decided by what its members varied over, which is stronger evidence than
    /// anything a parameter's own shape can offer, and widening it further
    /// measured worse: mocks began answering for each other.
    fn pin_lasting_query(consolidated: &mut MockConfig, group: &[MockConfig]) {
        let [only] = group else {
            return;
        };

        let recorded = Self::query_of(only);
        // Nothing to throw away means nothing to loosen. Moving a query out of
        // the URL trades an exact match for a subset one, and a mock that keeps
        // its exact match answers its own recording and no one else's.
        if !recorded
            .iter()
            .any(|(name, value)| pattern::is_volatile_parameter(name, value))
        {
            return;
        }

        let lasting: FxHashMap<String, String> = recorded
            .into_iter()
            .filter(|(name, value)| !pattern::is_volatile_parameter(name, value))
            .collect();

        let Some(match_config) = consolidated.match_config.as_mut() else {
            return;
        };
        match_config.query = lasting;
        // The parameters that survive move into `query`, which matches a subset,
        // so the mock stops caring about the ones it dropped rather than
        // demanding their absence.
        for url in &mut match_config.urls {
            if let Some((path, _)) = url.split_once('?') {
                *url = path.to_string();
            }
        }
        if let Some(url) = match_config.url.as_mut()
            && let Some((path, _)) = url.split_once('?')
        {
            *url = path.to_string();
        }
    }

    /// Every query parameter a recording matched on, from its URL and from the
    /// parameters the converter pinned one by one.
    fn query_of(mock: &MockConfig) -> Vec<(String, String)> {
        let url = pattern::request_url(mock);
        let mut parameters: Vec<(String, String)> =
            url.split_once('?').map_or_default(|(_, query)| {
                form_urlencoded::parse(query.as_bytes())
                    .map(|(name, value)| (name.into_owned(), value.into_owned()))
                    .collect()
            });

        if let Some(match_config) = mock.match_config.as_ref() {
            parameters.extend(
                match_config
                    .query
                    .iter()
                    .map(|(name, value)| (name.clone(), value.clone())),
            );
        }
        parameters
    }

    /// Relax a merged mock's request matchers to cover its whole group.
    ///
    /// A consolidated mock is cloned from one member, so it arrives carrying
    /// that member's pins -- the `$.query` body matcher that told three
    /// different searches apart, the `offset` the first page pinned. Keeping
    /// them means the merged mock answers only the recording it was cloned from
    /// and leaves the rest of its own group unmatched. A pin survives only if
    /// every member agreed on it.
    fn relax_match_to_group(consolidated: &mut MockConfig, group: &[MockConfig]) {
        let Some(match_config) = consolidated.match_config.as_mut() else {
            return;
        };

        match_config.query.retain(|name, value| {
            group.iter().all(|mock| {
                mock.match_config
                    .as_ref()
                    .and_then(|m| m.query.get(name))
                    .is_some_and(|other| other == value)
            })
        });

        match_config.body.retain(|name, value| {
            group.iter().all(|mock| {
                mock.match_config
                    .as_ref()
                    .and_then(|m| m.body.get(name))
                    .is_some_and(|other| other == value)
            })
        });

        // A GraphQL variable is pinned for the same reason a URL segment is
        // literal: it identifies the request. One that varies across the group
        // is the group's placeholder, and keeping it pinned leaves a mock that
        // stands for fourteen recordings matching only the one it was built
        // from -- while the other thirteen match nothing at all.
        if let Some(GraphQLMatchConfig::Structured {
            operation,
            variables,
            ..
        }) = match_config.graphql.as_mut()
        {
            variables.retain(|name, value| {
                group.iter().all(|mock| {
                    Self::graphql_variables(mock)
                        .is_some_and(|other| other.get(name) == Some(value))
                })
            });

            // Nothing left to pin: the operation name is the whole matcher, and
            // saying so plainly beats an empty structured form.
            if variables.is_empty()
                && let Some(operation) = operation.clone()
            {
                match_config.graphql = Some(GraphQLMatchConfig::Simple(operation));
            }
        }
    }

    /// The variables a recorded GraphQL mock pins, if it pins any.
    fn graphql_variables(mock: &MockConfig) -> Option<&FxHashMap<String, serde_json::Value>> {
        match mock.match_config.as_ref()?.graphql.as_ref()? {
            GraphQLMatchConfig::Structured { variables, .. } => Some(variables),
            _ => None,
        }
    }

    /// Create a smart template-based mock using Tera templates
    #[allow(clippy::indexing_slicing)] // `group[0]` guarded by callers ensuring non-empty group
    fn create_smart_template_mock(
        &self,
        group: Vec<MockConfig>,
        pattern: &str,
        analysis: &ResponseAnalysis,
        graphql_analysis: &analysis::GraphQLVariableAnalysis,
        outcome: &mut GroupOutcome,
    ) -> Vec<MockConfig> {
        let base_path = PatternDetector::extract_base_path(&group[0]);

        // Convert consolidator types to codegen types
        let response_structure: crate::codegen::ResponseStructure = analysis.into();
        let graphql_info: crate::codegen::GraphQLVariableInfo = graphql_analysis.into();

        let template_body = self.template_generator.generate_tera_template(
            &response_structure,
            &base_path,
            &graphql_info,
        );

        if let Err(e) = crate::template::validate_template(&template_body) {
            tracing::warn!(
                error = %e,
                template = %template_body,
                "generated template does not validate; keeping the group's mocks separate"
            );
            outcome.record_identity_lineage(&group);
            return group;
        }

        let mut template_mock = group[0].clone();
        template_mock.id = format!("{}-smart-template", group[0].id).into();
        // See the identical-response branch: a group's stand-in must outlive the
        // first request it answers.
        template_mock.once = false;
        outcome.record_group_lineage(&template_mock.id, &group);
        if let Some(ref mut match_config) = template_mock.match_config {
            match_config.urls = vec![pattern.to_string()];
            match_config.url = None;
        }
        Self::relax_match_to_group(&mut template_mock, &group);
        if self.options.generalize {
            Self::pin_lasting_query(&mut template_mock, &group);
        }

        // Extract common headers and status from the group
        let common_status = Self::extract_common_status(&group);
        let common_headers = Self::extract_common_headers(&group);

        template_mock.response_config = Some(ReturnConfig::Structured {
            status: common_status,
            headers: common_headers,
            body: None,
            template: Some(template_body),
            file: None,
            template_file: None,
            json: Box::new(serde_json::Value::Null),
            mcp: None,
            ai: None,
        });

        tracing::debug!(
            mock = %template_mock.id,
            dynamic_fields = analysis.varying_fields.len(),
            "generated smart template"
        );

        vec![template_mock]
    }

    /// Consolidate a recording and measure what the consolidation cost.
    ///
    /// `interactions` is the ground truth the collection was recorded from.
    /// Every one of them is replayed against the consolidated collection and
    /// against the original, so the report separates "consolidation broke this"
    /// from "this was never replayable".
    pub async fn consolidate_verified(
        &mut self,
        interactions: &[RecordedInteraction],
        original: MockCollectionConfig,
        fidelity_options: &FidelityOptions,
    ) -> Result<(MockCollectionConfig, FidelityReport)> {
        let consolidated = self.consolidate(original.clone())?;
        let report = fidelity::verify(
            interactions,
            &original,
            &consolidated,
            &self.provenance,
            fidelity_options,
        )
        .await?;
        Ok((consolidated, report))
    }

    /// Get consolidation statistics
    pub fn stats(&self) -> &ConsolidationStats {
        &self.stats
    }

    /// Which original mocks each consolidated mock now answers for.
    ///
    /// Empty until [`Self::consolidate`] has run.
    pub fn provenance(&self) -> &Provenance {
        &self.provenance
    }

    /// Extract common status code from a group of mocks (if all are the same)
    #[allow(clippy::indexing_slicing)] // `group[0]` safe: `group.is_empty()` returns early
    fn extract_common_status(group: &[MockConfig]) -> Option<u16> {
        if group.is_empty() {
            return None;
        }

        let first_status = group[0]
            .response_config
            .as_ref()
            .and_then(crate::config::ResponseConfig::status);

        // Check if all mocks have the same status
        let all_same = group.iter().all(|mock| {
            mock.response_config
                .as_ref()
                .and_then(crate::config::ResponseConfig::status)
                == first_status
        });

        if all_same { first_status } else { None }
    }

    /// Extract common headers from a group of mocks
    #[allow(clippy::indexing_slicing)] // `group[0]` safe: `group.is_empty()` returns early
    fn extract_common_headers(group: &[MockConfig]) -> FxHashMap<String, String> {
        if group.is_empty() {
            return FxHashMap::default();
        }

        // Get headers from first mock
        let first_headers = group[0]
            .response_config
            .as_ref()
            .and_then(|r| r.headers())
            .cloned()
            .unwrap_or_default();

        // Find headers that are common across all mocks (same key and value)
        let mut common_headers = FxHashMap::default();

        for (key, value) in &first_headers {
            let is_common = group.iter().all(|mock| {
                mock.response_config
                    .as_ref()
                    .and_then(|r| r.headers())
                    .and_then(|h| h.get(key))
                    .is_some_and(|v| v == value)
            });

            if is_common {
                common_headers.insert(key.clone(), value.clone());
            }
        }

        common_headers
    }

    // -----------------------------------------------------------------------
    // MCP-aware consolidation
    // -----------------------------------------------------------------------

    /// Partition mocks belonging to MCP endpoints away from regular HTTP/GraphQL mocks.
    ///
    /// Identifies every `(host, path)` endpoint that carries at least one `match.mcp` mock,
    /// and also collects `GET`/`DELETE` mocks targeting those exact MCP endpoints so
    /// ephemeral Streamable HTTP SSE/teardown calls are cleanly dropped.
    fn partition_mcp_mocks(mocks: Vec<MockConfig>) -> (Vec<MockConfig>, Vec<MockConfig>) {
        use rustc_hash::FxHashSet;

        let mut mcp_endpoints: FxHashSet<(Option<String>, String)> = FxHashSet::default();
        for mock in &mocks {
            if mock.serve.is_none() && mock.match_config.as_ref().is_some_and(|m| m.mcp.is_some()) {
                mcp_endpoints.insert(Self::mcp_endpoint_identity(mock));
            }
        }

        if mcp_endpoints.is_empty() {
            return (Vec::new(), mocks);
        }

        let mut mcp_mocks = Vec::new();
        let mut other_mocks = Vec::new();
        for mock in mocks {
            if mock.serve.is_some() {
                other_mocks.push(mock);
                continue;
            }
            let has_mcp = mock.match_config.as_ref().is_some_and(|m| m.mcp.is_some());
            if has_mcp {
                mcp_mocks.push(mock);
                continue;
            }
            let ep = Self::mcp_endpoint_identity(&mock);
            let is_ephemeral_http = mock.match_config.as_ref().is_some_and(|m| {
                let all_methods = m.methods.iter().chain(m.method.iter());
                let mut saw_any = false;
                let mut all_get_or_delete = true;
                for meth in all_methods {
                    saw_any = true;
                    if !meth.eq_ignore_ascii_case("GET") && !meth.eq_ignore_ascii_case("DELETE") {
                        all_get_or_delete = false;
                    }
                }
                saw_any && all_get_or_delete
            });
            if is_ephemeral_http && mcp_endpoints.contains(&ep) {
                mcp_mocks.push(mock);
            } else {
                other_mocks.push(mock);
            }
        }

        (mcp_mocks, other_mocks)
    }

    fn mcp_endpoint_identity(mock: &MockConfig) -> (Option<String>, String) {
        let host = mock.match_config.as_ref().and_then(|m| m.host.clone());
        let raw_url = pattern::request_url(mock);
        let path = raw_url
            .split_once('?')
            .map_or(raw_url.as_str(), |(p, _)| p)
            .to_string();
        let norm_path = if path.is_empty() {
            "/mcp".to_string()
        } else {
            path
        };
        (host, norm_path)
    }

    /// Consolidate recorded MCP interactions per `(host, path)` endpoint.
    ///
    /// - Drop ephemeral `ping`, `notifications/*`, `logging/setLevel`, `GET`, and `DELETE` calls.
    /// - Collapse `initialize` + `tools/list` + `resources/list` + `resources/templates/list` +
    ///   `prompts/list` + parameterized capability calls into `serve: { protocol: mcp, mcp: { ... } }`.
    /// - Generalize varying `tools/call` & `prompts/get` arguments into `{{ args.<key> }}` templates.
    /// - Infer RFC 6570 URI templates (`logs://service/{name}`) from `resources/read` calls.
    fn consolidate_mcp_mocks(&self, mcp_mocks: Vec<MockConfig>) -> GroupOutcome {
        let mut outcome = GroupOutcome::default();

        // Group by (host, path) preserving deterministic first-seen order.
        let mut endpoint_order: Vec<(Option<String>, String)> = Vec::new();
        let mut by_endpoint: FxHashMap<(Option<String>, String), Vec<MockConfig>> =
            FxHashMap::default();

        for mock in mcp_mocks {
            let key = Self::mcp_endpoint_identity(&mock);
            if !by_endpoint.contains_key(&key) {
                endpoint_order.push(key.clone());
            }
            by_endpoint.entry(key).or_default().push(mock);
        }

        for (ep_idx, ep_key) in endpoint_order.into_iter().enumerate() {
            let Some(group) = by_endpoint.remove(&ep_key) else {
                continue;
            };
            self.consolidate_mcp_endpoint(ep_idx, ep_key, group, &mut outcome);
        }

        outcome
    }

    fn consolidate_mcp_endpoint(
        &self,
        ep_idx: usize,
        ep_key: (Option<String>, String),
        group: Vec<MockConfig>,
        outcome: &mut GroupOutcome,
    ) {
        use crate::config::MatchConfig;
        use crate::config::mcp::{
            McpMatchConfig, McpMatchStructured, McpPromptArgConfig, McpPromptConfig,
            McpResourceConfig, McpResourceTemplateConfig, McpResponseConfig, McpServeOptions,
            McpSessionsConfig, McpToolAnnotationsConfig, McpToolConfig, McpToolExecutionConfig,
        };
        use crate::config::parser::ServeConfig;
        use crate::config::serve::{Behaviour, SERVED_PRIORITY};

        let (host, endpoint_path) = ep_key;
        let mut serve_opts = McpServeOptions {
            sessions: McpSessionsConfig {
                enabled: true,
                required: false,
                event_buffer_size: 256,
            },
            ..McpServeOptions::default()
        };

        let mut source_ids_for_serve: Vec<lean_string::LeanString> = Vec::new();
        let mut tool_catalog_order: Vec<String> = Vec::new();
        let mut tool_catalog: FxHashMap<String, McpToolConfig> = FxHashMap::default();
        let mut resource_catalog_order: Vec<String> = Vec::new();
        let mut resource_catalog: FxHashMap<String, McpResourceConfig> = FxHashMap::default();
        let mut template_catalog: Vec<McpResourceTemplateConfig> = Vec::new();
        let mut prompt_catalog_order: Vec<String> = Vec::new();
        let mut prompt_catalog: FxHashMap<String, McpPromptConfig> = FxHashMap::default();

        let mut tool_call_order: Vec<String> = Vec::new();
        let mut tool_calls: FxHashMap<String, Vec<MockConfig>> = FxHashMap::default();
        let mut resource_reads: Vec<(String, MockConfig)> = Vec::new();
        let mut prompt_get_order: Vec<String> = Vec::new();
        let mut prompt_gets: FxHashMap<String, Vec<MockConfig>> = FxHashMap::default();
        let mut passthrough_mocks: Vec<MockConfig> = Vec::new();

        for mock in group {
            let mcp_match = mock.match_config.as_ref().and_then(|m| m.mcp.as_ref());

            let Some(mcp_match) = mcp_match else {
                // Ephemeral GET / DELETE on the MCP endpoint
                outcome.duplicates_removed += 1;
                continue;
            };

            match mcp_match {
                McpMatchConfig::Simple(method) => match method.as_str() {
                    "ping" | "logging/setLevel" => {
                        outcome.duplicates_removed += 1;
                    }
                    m if m.starts_with("notifications/") => {
                        outcome.duplicates_removed += 1;
                    }
                    "initialize" => {
                        source_ids_for_serve.push(mock.id.clone());
                        if let Some(res) = Self::extract_mcp_rpc_result(&mock) {
                            if let Some(ver) =
                                res.get("protocolVersion").and_then(JsonValue::as_str)
                            {
                                serve_opts.protocol_version = Some(ver.to_string());
                            }
                            if let Some(si) = res.get("serverInfo").and_then(JsonValue::as_object) {
                                if let Some(name) = si.get("name").and_then(JsonValue::as_str) {
                                    serve_opts.server_name = name.to_string();
                                }
                                if let Some(ver) = si.get("version").and_then(JsonValue::as_str) {
                                    serve_opts.server_version = ver.to_string();
                                }
                            }
                            if let Some(inst) = res.get("instructions").and_then(JsonValue::as_str)
                            {
                                serve_opts.instructions = Some(inst.to_string());
                            }
                        }
                    }
                    "tools/list" => {
                        source_ids_for_serve.push(mock.id.clone());
                        if let Some(res) = Self::extract_mcp_rpc_result(&mock)
                            && let Some(arr) = res.get("tools").and_then(JsonValue::as_array)
                        {
                            for item in arr {
                                let Some(name) = item.get("name").and_then(JsonValue::as_str)
                                else {
                                    continue;
                                };
                                if !tool_catalog.contains_key(name) {
                                    tool_catalog_order.push(name.to_string());
                                }
                                let annotations = item.get("annotations").and_then(|v| {
                                    serde_json::from_value::<McpToolAnnotationsConfig>(v.clone())
                                        .ok()
                                });
                                let execution = item.get("execution").and_then(|v| {
                                    serde_json::from_value::<McpToolExecutionConfig>(v.clone()).ok()
                                });
                                let input_schema = item
                                    .get("inputSchema")
                                    .or_else(|| item.get("input_schema"))
                                    .cloned()
                                    .unwrap_or_else(|| {
                                        serde_json::json!({ "type": "object", "properties": {} })
                                    });
                                tool_catalog.insert(
                                    name.to_string(),
                                    McpToolConfig {
                                        name: name.to_string(),
                                        title: item
                                            .get("title")
                                            .and_then(JsonValue::as_str)
                                            .map(str::to_string),
                                        description: item
                                            .get("description")
                                            .and_then(JsonValue::as_str)
                                            .map(str::to_string),
                                        input_schema,
                                        output_schema: item
                                            .get("outputSchema")
                                            .or_else(|| item.get("output_schema"))
                                            .cloned(),
                                        annotations,
                                        execution,
                                        result: None,
                                        content: None,
                                        structured_content: None,
                                        is_error: false,
                                        progress_steps: Vec::new(),
                                        logs: Vec::new(),
                                        elicitation: None,
                                        sampling: None,
                                    },
                                );
                            }
                        }
                    }
                    "resources/list" => {
                        source_ids_for_serve.push(mock.id.clone());
                        if let Some(res) = Self::extract_mcp_rpc_result(&mock)
                            && let Some(arr) = res.get("resources").and_then(JsonValue::as_array)
                        {
                            for item in arr {
                                let Some(uri) = item.get("uri").and_then(JsonValue::as_str) else {
                                    continue;
                                };
                                let name =
                                    item.get("name").and_then(JsonValue::as_str).unwrap_or(uri);
                                if !resource_catalog.contains_key(uri) {
                                    resource_catalog_order.push(uri.to_string());
                                }
                                resource_catalog.insert(
                                    uri.to_string(),
                                    McpResourceConfig {
                                        uri: uri.to_string(),
                                        name: name.to_string(),
                                        description: item
                                            .get("description")
                                            .and_then(JsonValue::as_str)
                                            .map(str::to_string),
                                        mime_type: item
                                            .get("mimeType")
                                            .or_else(|| item.get("mime_type"))
                                            .and_then(JsonValue::as_str)
                                            .map(str::to_string),
                                        text: None,
                                        blob: None,
                                    },
                                );
                            }
                        }
                    }
                    "resources/templates/list" => {
                        source_ids_for_serve.push(mock.id.clone());
                        if let Some(res) = Self::extract_mcp_rpc_result(&mock)
                            && let Some(arr) =
                                res.get("resourceTemplates").and_then(JsonValue::as_array)
                        {
                            for item in arr {
                                let Some(uri_tmpl) = item
                                    .get("uriTemplate")
                                    .or_else(|| item.get("uri_template"))
                                    .and_then(JsonValue::as_str)
                                else {
                                    continue;
                                };
                                if template_catalog.iter().any(|t| t.uri_template == uri_tmpl) {
                                    continue;
                                }
                                let name = item
                                    .get("name")
                                    .and_then(JsonValue::as_str)
                                    .unwrap_or(uri_tmpl);
                                template_catalog.push(McpResourceTemplateConfig {
                                    uri_template: uri_tmpl.to_string(),
                                    name: name.to_string(),
                                    description: item
                                        .get("description")
                                        .and_then(JsonValue::as_str)
                                        .map(str::to_string),
                                    mime_type: item
                                        .get("mimeType")
                                        .or_else(|| item.get("mime_type"))
                                        .and_then(JsonValue::as_str)
                                        .map(str::to_string),
                                });
                            }
                        }
                    }
                    "prompts/list" => {
                        source_ids_for_serve.push(mock.id.clone());
                        if let Some(res) = Self::extract_mcp_rpc_result(&mock)
                            && let Some(arr) = res.get("prompts").and_then(JsonValue::as_array)
                        {
                            for item in arr {
                                let Some(name) = item.get("name").and_then(JsonValue::as_str)
                                else {
                                    continue;
                                };
                                if !prompt_catalog.contains_key(name) {
                                    prompt_catalog_order.push(name.to_string());
                                }
                                let arguments: Vec<McpPromptArgConfig> = item
                                    .get("arguments")
                                    .and_then(JsonValue::as_array)
                                    .map_or_default(|args| {
                                        args.iter()
                                            .filter_map(|a| {
                                                serde_json::from_value::<McpPromptArgConfig>(
                                                    a.clone(),
                                                )
                                                .ok()
                                            })
                                            .collect()
                                    });
                                prompt_catalog.insert(
                                    name.to_string(),
                                    McpPromptConfig {
                                        name: name.to_string(),
                                        description: item
                                            .get("description")
                                            .and_then(JsonValue::as_str)
                                            .map(str::to_string),
                                        arguments,
                                        messages: Vec::new(),
                                    },
                                );
                            }
                        }
                    }
                    _ => passthrough_mocks.push(mock),
                },
                McpMatchConfig::Structured(s) => {
                    if let Some(tool_name) = s.tool.clone() {
                        if !tool_calls.contains_key(&tool_name) {
                            tool_call_order.push(tool_name.clone());
                        }
                        tool_calls.entry(tool_name).or_default().push(mock);
                    } else if let Some(uri) = s.resource.clone() {
                        resource_reads.push((uri, mock));
                    } else if let Some(prompt_name) = s.prompt.clone() {
                        if !prompt_gets.contains_key(&prompt_name) {
                            prompt_get_order.push(prompt_name.clone());
                        }
                        prompt_gets.entry(prompt_name).or_default().push(mock);
                    } else {
                        passthrough_mocks.push(mock);
                    }
                }
            }
        }

        let mut override_mocks: Vec<MockConfig> = Vec::new();

        // 1. Fold `tools/call` groups into `serve.mcp.tools` (generalizing varying arguments).
        for tool_name in tool_call_order {
            let Some(calls) = tool_calls.remove(&tool_name) else {
                continue;
            };
            for m in &calls {
                source_ids_for_serve.push(m.id.clone());
            }

            let arg_analysis = ResponseAnalyzer::analyze_mcp_arguments(&calls);
            let extracted: Vec<(McpResponseConfig, FxHashMap<String, JsonValue>)> = calls
                .iter()
                .map(|m| {
                    (
                        Self::extract_mcp_response_from_mock(m, "tools/call"),
                        analysis::extract_mcp_arguments(m),
                    )
                })
                .collect();

            let (synthesized, used_template) =
                self.synthesize_mcp_tool_response(&extracted, &arg_analysis.varying_arguments);
            if calls.len() > 1 {
                outcome.patterns_detected += 1;
            }
            if used_template {
                outcome.templates_created += 1;
            }

            if !tool_catalog.contains_key(&tool_name) {
                tool_catalog_order.push(tool_name.clone());
            }
            let entry = tool_catalog
                .entry(tool_name.clone())
                .or_insert_with(|| McpToolConfig {
                    name: tool_name.clone(),
                    title: None,
                    description: None,
                    input_schema: serde_json::json!({ "type": "object", "properties": {} }),
                    output_schema: None,
                    annotations: None,
                    execution: None,
                    result: None,
                    content: None,
                    structured_content: None,
                    is_error: false,
                    progress_steps: Vec::new(),
                    logs: Vec::new(),
                    elicitation: None,
                    sampling: None,
                });
            entry.result = synthesized.text;
            entry.content = synthesized.content;
            entry.structured_content = synthesized.structured_content;
            entry.is_error = synthesized.is_error;
            entry.progress_steps = synthesized.progress;
            entry.logs = synthesized.logs;
        }

        for tool_name in tool_catalog_order {
            if let Some(tool) = tool_catalog.remove(&tool_name) {
                serve_opts.tools.push(tool);
            }
        }

        // 2. Fold `resources/read` groups: infer RFC 6570 URI templates for varying URIs,
        //    or merge static URIs directly into `serve.mcp.resources`.
        let mut res_bucket_order: Vec<(String, usize)> = Vec::new();
        let mut res_buckets: FxHashMap<(String, usize), Vec<(String, MockConfig)>> =
            FxHashMap::default();
        for (uri, mock) in resource_reads {
            let bucket_key = Self::resource_uri_bucket_key(&uri);
            if !res_buckets.contains_key(&bucket_key) {
                res_bucket_order.push(bucket_key.clone());
            }
            res_buckets.entry(bucket_key).or_default().push((uri, mock));
        }

        for bucket_key in res_bucket_order {
            let Some(entries) = res_buckets.remove(&bucket_key) else {
                continue;
            };
            let uris: Vec<&str> = entries.iter().map(|(u, _)| u.as_str()).collect();
            if let Some((uri_template, capture_names)) = analysis::infer_mcp_uri_template(&uris) {
                outcome.patterns_detected += 1;

                // Extract per-URI captures using McpPattern::parse so we can template `resource_text`
                let parsed_pattern = crate::types::McpPattern::parse(&uri_template, true).ok();
                let mut text_samples: Vec<(String, FxHashMap<String, JsonValue>)> = Vec::new();
                let mut common_mime: Option<String> = None;

                for (uri, mock) in &entries {
                    let resp = Self::extract_mcp_response_from_mock(mock, "resources/read");
                    if common_mime.is_none() {
                        common_mime = resp.mime_type;
                    }
                    let captures_map: FxHashMap<String, JsonValue> = parsed_pattern
                        .as_ref()
                        .and_then(|pat| pat.extract_captures(uri))
                        .map_or_default(|caps| {
                            caps.into_iter()
                                .map(|(k, v)| (k, JsonValue::String(v)))
                                .collect()
                        });
                    if let Some(txt) = resp.resource_text.or(resp.text) {
                        text_samples.push((txt, captures_map));
                    }
                }

                let templated_text = if self.options.enable_templates && text_samples.len() >= 2 {
                    let borrowed: Vec<(&str, &FxHashMap<String, JsonValue>)> =
                        text_samples.iter().map(|(t, c)| (t.as_str(), c)).collect();
                    match analysis::template_mcp_string_with_args(
                        &borrowed,
                        &capture_names,
                        "captures",
                    ) {
                        Some(tmpl) => {
                            outcome.templates_created += 1;
                            Some(tmpl)
                        }
                        None => text_samples.first().map(|(t, _)| t.clone()),
                    }
                } else {
                    text_samples.first().map(|(t, _)| t.clone())
                };

                if !template_catalog
                    .iter()
                    .any(|t| t.uri_template == uri_template)
                {
                    let tmpl_name = uri_template
                        .split("://")
                        .nth(1)
                        .and_then(|rest| rest.split('/').next())
                        .filter(|s| !s.is_empty() && !s.starts_with('{'))
                        .unwrap_or("resource")
                        .to_string();
                    template_catalog.push(McpResourceTemplateConfig {
                        uri_template: uri_template.clone(),
                        name: tmpl_name,
                        description: None,
                        mime_type: common_mime.clone(),
                    });
                }

                let override_id = format!("mcp-resource-template-{}", override_mocks.len() + 1);
                let mock_refs: Vec<MockConfig> = entries.iter().map(|(_, m)| m.clone()).collect();
                outcome.record_group_lineage(&override_id, &mock_refs);

                override_mocks.push(MockConfig {
                    id: override_id.into(),
                    priority: SERVED_PRIORITY.saturating_add(10),
                    enabled: true,
                    match_config: Some(MatchConfig {
                        url: Some(endpoint_path.clone()),
                        host: host.clone(),
                        mcp: Some(McpMatchConfig::Structured(Box::new(McpMatchStructured {
                            resource: Some(uri_template),
                            ..McpMatchStructured::default()
                        }))),
                        ..MatchConfig::default()
                    }),
                    response_config: Some(ReturnConfig::Structured {
                        status: None,
                        headers: FxHashMap::default(),
                        body: None,
                        template: None,
                        file: None,
                        template_file: None,
                        json: Box::new(JsonValue::Null),
                        mcp: Some(Box::new(McpResponseConfig {
                            resource_text: templated_text,
                            mime_type: common_mime,
                            ..McpResponseConfig::default()
                        })),
                        ai: None,
                    }),
                    ..MockConfig::default()
                });
            } else {
                for (uri, mock) in entries {
                    source_ids_for_serve.push(mock.id.clone());
                    let resp = Self::extract_mcp_response_from_mock(&mock, "resources/read");
                    if !resource_catalog.contains_key(&uri) {
                        resource_catalog_order.push(uri.clone());
                    }
                    let entry =
                        resource_catalog
                            .entry(uri.clone())
                            .or_insert_with(|| McpResourceConfig {
                                uri: uri.clone(),
                                name: uri.clone(),
                                description: None,
                                mime_type: None,
                                text: None,
                                blob: None,
                            });
                    if resp.mime_type.is_some() {
                        entry.mime_type = resp.mime_type;
                    }
                    if resp.resource_text.is_some() {
                        entry.text = resp.resource_text;
                    } else if resp.text.is_some() {
                        entry.text = resp.text;
                    }
                    if resp.resource_blob.is_some() {
                        entry.blob = resp.resource_blob;
                    }
                }
            }
        }

        for uri in resource_catalog_order {
            if let Some(res) = resource_catalog.remove(&uri) {
                serve_opts.resources.push(res);
            }
        }
        serve_opts.resource_templates = template_catalog;

        // 3. Fold `prompts/get` groups into `serve.mcp.prompts` (generalizing arguments).
        for prompt_name in prompt_get_order {
            let Some(gets) = prompt_gets.remove(&prompt_name) else {
                continue;
            };
            for m in &gets {
                source_ids_for_serve.push(m.id.clone());
            }

            let arg_analysis = ResponseAnalyzer::analyze_mcp_arguments(&gets);
            let extracted: Vec<(McpResponseConfig, FxHashMap<String, JsonValue>)> = gets
                .iter()
                .map(|m| {
                    (
                        Self::extract_mcp_response_from_mock(m, "prompts/get"),
                        analysis::extract_mcp_arguments(m),
                    )
                })
                .collect();

            if gets.len() > 1 {
                outcome.patterns_detected += 1;
            }

            let msg_arrays: Vec<(JsonValue, &FxHashMap<String, JsonValue>)> = extracted
                .iter()
                .filter_map(|(resp, args)| {
                    resp.messages
                        .as_ref()
                        .map(|m| (JsonValue::Array(m.clone()), args))
                })
                .collect();

            let templated_messages: Vec<JsonValue> = if self.options.enable_templates
                && msg_arrays.len() >= 2
                && !arg_analysis.varying_arguments.is_empty()
            {
                let borrowed: Vec<(&JsonValue, &FxHashMap<String, JsonValue>)> =
                    msg_arrays.iter().map(|(v, a)| (v, *a)).collect();
                let rendered = analysis::template_mcp_value_with_args(
                    &borrowed,
                    &arg_analysis.varying_arguments,
                    "args",
                );
                if rendered.to_string().contains("{{ args.") {
                    outcome.templates_created += 1;
                }
                rendered.as_array().cloned().unwrap_or_default()
            } else {
                extracted
                    .first()
                    .and_then(|(r, _)| r.messages.clone())
                    .unwrap_or_default()
            };

            let desc = extracted.first().and_then(|(r, _)| r.description.clone());

            if !prompt_catalog.contains_key(&prompt_name) {
                prompt_catalog_order.push(prompt_name.clone());
            }
            let entry = prompt_catalog
                .entry(prompt_name.clone())
                .or_insert_with(|| McpPromptConfig {
                    name: prompt_name.clone(),
                    description: None,
                    arguments: Vec::new(),
                    messages: Vec::new(),
                });
            if entry.description.is_none() {
                entry.description = desc;
            }
            entry.messages = templated_messages;
        }

        for prompt_name in prompt_catalog_order {
            if let Some(prompt) = prompt_catalog.remove(&prompt_name) {
                serve_opts.prompts.push(prompt);
            }
        }

        // 4. Emit synthesized `serve: { protocol: mcp, mcp: { ... } }` mock.
        let serve_id = if ep_idx == 0 {
            format!("{}-mcp", serve_opts.server_name)
        } else {
            format!("{}-mcp-{}", serve_opts.server_name, ep_idx + 1)
        };
        if !source_ids_for_serve.is_empty() {
            outcome
                .provenance
                .record(serve_id.as_str(), source_ids_for_serve);
        }

        let serve_mock = MockConfig {
            id: serve_id.into(),
            priority: SERVED_PRIORITY,
            enabled: true,
            match_config: Some(MatchConfig {
                url: Some(endpoint_path),
                host,
                ..MatchConfig::default()
            }),
            serve: Some(ServeConfig::Explicit {
                protocol: "mcp".to_string(),
                schema: None,
                behaviour: Behaviour::none(),
                mcp: Some(Box::new(serve_opts)),
            }),
            ..MockConfig::default()
        };

        outcome.mocks.push(serve_mock);
        outcome.mocks.extend(override_mocks);
        for mock in passthrough_mocks {
            outcome.provenance.record_identity(mock.id.clone());
            outcome.mocks.push(mock);
        }
    }

    fn resource_uri_bucket_key(uri: &str) -> (String, usize) {
        if let Some((scheme, rest)) = uri.split_once("://") {
            let segs: Vec<&str> = rest.split('/').collect();
            let first = segs.first().copied().unwrap_or("");
            let prefix = if segs.len() > 1 {
                format!("{scheme}://{first}")
            } else {
                format!("{scheme}://")
            };
            (prefix, segs.len())
        } else {
            (uri.to_string(), 1)
        }
    }

    fn synthesize_mcp_tool_response(
        &self,
        samples: &[(
            crate::config::mcp::McpResponseConfig,
            FxHashMap<String, JsonValue>,
        )],
        varying_keys: &[String],
    ) -> (crate::config::mcp::McpResponseConfig, bool) {
        use crate::config::mcp::McpResponseConfig;

        let Some((first_resp, _)) = samples.first() else {
            return (McpResponseConfig::default(), false);
        };

        if samples.len() < 2 || !self.options.enable_templates || varying_keys.is_empty() {
            return (first_resp.clone(), false);
        }

        let mut out = first_resp.clone();
        let mut used_template = false;

        // Template `text`
        let text_samples: Vec<(&str, &FxHashMap<String, JsonValue>)> = samples
            .iter()
            .filter_map(|(r, a)| r.text.as_deref().map(|t| (t, a)))
            .collect();
        if text_samples.len() == samples.len()
            && let Some(tmpl) =
                analysis::template_mcp_string_with_args(&text_samples, varying_keys, "args")
        {
            out.text = Some(tmpl);
            used_template = true;
        }

        // Template `structured_content`
        let structured_samples: Vec<(&JsonValue, &FxHashMap<String, JsonValue>)> = samples
            .iter()
            .filter_map(|(r, a)| r.structured_content.as_ref().map(|v| (v, a)))
            .collect();
        if structured_samples.len() == samples.len() {
            let templated =
                analysis::template_mcp_value_with_args(&structured_samples, varying_keys, "args");
            if templated.to_string().contains("{{ args.") {
                used_template = true;
            }
            out.structured_content = Some(templated);
        }

        // Template `content` array when present
        let content_owned: Vec<(JsonValue, &FxHashMap<String, JsonValue>)> = samples
            .iter()
            .filter_map(|(r, a)| r.content.as_ref().map(|c| (JsonValue::Array(c.clone()), a)))
            .collect();
        if content_owned.len() == samples.len() {
            let borrowed: Vec<(&JsonValue, &FxHashMap<String, JsonValue>)> =
                content_owned.iter().map(|(v, a)| (v, *a)).collect();
            let templated = analysis::template_mcp_value_with_args(&borrowed, varying_keys, "args");
            if templated.to_string().contains("{{ args.") {
                used_template = true;
            }
            if let Some(arr) = templated.as_array() {
                out.content = Some(arr.clone());
            }
        }

        // Template `logs` data when every sample emitted the same number of logs
        let first_log_len = first_resp.logs.len();
        if first_log_len > 0 && samples.iter().all(|(r, _)| r.logs.len() == first_log_len) {
            for idx in 0..first_log_len {
                let log_data_samples: Vec<(&JsonValue, &FxHashMap<String, JsonValue>)> = samples
                    .iter()
                    .filter_map(|(r, a)| r.logs.get(idx).map(|l| (&l.data, a)))
                    .collect();
                if log_data_samples.len() == samples.len()
                    && let Some(slot) = out.logs.get_mut(idx)
                {
                    let templated = analysis::template_mcp_value_with_args(
                        &log_data_samples,
                        varying_keys,
                        "args",
                    );
                    if templated.to_string().contains("{{ args.") {
                        used_template = true;
                    }
                    slot.data = templated;
                }
            }
        }

        // Template `progress` messages when every sample emitted the same steps
        let first_prog_len = first_resp.progress.len();
        if first_prog_len > 0
            && samples
                .iter()
                .all(|(r, _)| r.progress.len() == first_prog_len)
        {
            for idx in 0..first_prog_len {
                let msg_samples: Vec<(&str, &FxHashMap<String, JsonValue>)> = samples
                    .iter()
                    .filter_map(|(r, a)| {
                        r.progress
                            .get(idx)
                            .and_then(|p| p.message.as_deref())
                            .map(|m| (m, a))
                    })
                    .collect();
                if msg_samples.len() == samples.len()
                    && let Some(tmpl) =
                        analysis::template_mcp_string_with_args(&msg_samples, varying_keys, "args")
                    && let Some(slot) = out.progress.get_mut(idx)
                {
                    slot.message = Some(tmpl);
                    used_template = true;
                }
            }
        }

        (out, used_template)
    }

    fn extract_mcp_rpc_result(mock: &MockConfig) -> Option<JsonValue> {
        let rc = mock.response_config.as_ref()?;
        if let ReturnConfig::Structured {
            mcp: Some(mcp_resp),
            ..
        } = rc
            && let Some(ref raw) = mcp_resp.raw_result
        {
            return Some(raw.clone());
        }
        let body = rc.body()?;
        let parsed: JsonValue = serde_json::from_str(body).ok()?;
        parsed.get("result").cloned()
    }

    fn extract_mcp_response_from_mock(
        mock: &MockConfig,
        method: &str,
    ) -> crate::config::mcp::McpResponseConfig {
        use crate::config::mcp::McpResponseConfig;

        if let Some(ReturnConfig::Structured {
            mcp: Some(mcp_resp),
            ..
        }) = mock.response_config.as_ref()
        {
            return (**mcp_resp).clone();
        }

        // Fallback when response was stored as raw JSON-RPC response body
        let Some(res) = Self::extract_mcp_rpc_result(mock) else {
            return McpResponseConfig::default();
        };
        let mut cfg = McpResponseConfig::default();
        match method {
            "tools/call" => {
                cfg.is_error = res
                    .get("isError")
                    .and_then(JsonValue::as_bool)
                    .unwrap_or(false);
                cfg.structured_content = res.get("structuredContent").cloned();
                if let Some(blocks) = res.get("content").and_then(JsonValue::as_array) {
                    if blocks.len() == 1
                        && let Some(first) = blocks.first()
                        && first.get("type").and_then(JsonValue::as_str) == Some("text")
                        && let Some(text) = first.get("text").and_then(JsonValue::as_str)
                    {
                        cfg.text = Some(text.to_string());
                    } else if !blocks.is_empty() {
                        cfg.content = Some(blocks.clone());
                    }
                }
            }
            "resources/read" => {
                if let Some(item) = res
                    .get("contents")
                    .and_then(JsonValue::as_array)
                    .and_then(|arr| arr.first())
                {
                    cfg.uri = item
                        .get("uri")
                        .and_then(JsonValue::as_str)
                        .map(str::to_string);
                    cfg.mime_type = item
                        .get("mimeType")
                        .and_then(JsonValue::as_str)
                        .map(str::to_string);
                    cfg.resource_text = item
                        .get("text")
                        .and_then(JsonValue::as_str)
                        .map(str::to_string);
                    cfg.resource_blob = item
                        .get("blob")
                        .and_then(JsonValue::as_str)
                        .map(str::to_string);
                }
            }
            "prompts/get" => {
                cfg.description = res
                    .get("description")
                    .and_then(JsonValue::as_str)
                    .map(str::to_string);
                cfg.messages = res.get("messages").and_then(JsonValue::as_array).cloned();
            }
            _ => {
                cfg.raw_result = Some(res);
            }
        }
        cfg
    }
}

impl Default for MockConsolidator {
    fn default() -> Self {
        Self::new()
    }
}

fn redact_mocks(profile: &dyn ConsolidationProfile, mocks: &mut [MockConfig]) {
    for mock in mocks {
        let Some(ref mut response) = mock.response_config else {
            continue;
        };
        match response {
            ReturnConfig::Structured { body, json, .. } => {
                if !json.is_null() {
                    let _ = redact_json_value(profile, json, "");
                }
                if let Some(body_str) = body.as_mut()
                    && let Ok(mut parsed) = serde_json::from_str::<JsonValue>(body_str)
                    && redact_json_value(profile, &mut parsed, "")
                    && let Ok(serialized) = serde_json::to_string(&parsed)
                {
                    *body_str = serialized;
                }
            }
            ReturnConfig::Template(body_str) => {
                if let Ok(mut parsed) = serde_json::from_str::<JsonValue>(body_str)
                    && redact_json_value(profile, &mut parsed, "")
                    && let Ok(serialized) = serde_json::to_string(&parsed)
                {
                    *body_str = serialized;
                }
            }
            ReturnConfig::StatusShortcuts(map) => {
                for body_str in map.values_mut() {
                    if let Ok(mut parsed) = serde_json::from_str::<JsonValue>(body_str)
                        && redact_json_value(profile, &mut parsed, "")
                        && let Ok(serialized) = serde_json::to_string(&parsed)
                    {
                        *body_str = serialized;
                    }
                }
            }
        }
    }
}

fn redact_json_value(
    profile: &dyn ConsolidationProfile,
    value: &mut JsonValue,
    prefix: &str,
) -> bool {
    let mut changed = false;
    match value {
        JsonValue::Object(map) => {
            for (key, child) in map.iter_mut() {
                let path = if prefix.is_empty() {
                    key.clone()
                } else {
                    format!("{prefix}.{key}")
                };
                if let Some(replacement) = profile.redact(&path, child) {
                    *child = replacement;
                    changed = true;
                } else if redact_json_value(profile, child, &path) {
                    changed = true;
                }
            }
        }
        JsonValue::Array(items) => {
            for item in items.iter_mut() {
                if redact_json_value(profile, item, prefix) {
                    changed = true;
                }
            }
        }
        _ => {}
    }
    changed
}
