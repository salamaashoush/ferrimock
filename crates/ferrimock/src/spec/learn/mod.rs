//! From traffic to a backend that remembers.
//!
//! A recording holds answers. What answers a client that does something else is
//! the API behind them: which things it has, how they belong together, what is
//! done to them. That is read off the traffic here and written down as an
//! OpenAPI document and the records that were seen, which the world serves like
//! any other. A request that creates something is then followed by one that
//! finds it.
//!
//! Nothing here is taken on trust. The recording is replayed against what was
//! learned, and an operation that does not answer as it did is served from the
//! recording instead. The [`Report`] says which is which, and why.

mod document;
mod entities;
mod replay;
mod traffic;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::Serialize;
use serde_json::{Map as JsonMap, Value as JsonValue};

use crate::config::parser::{
    CascadeDelete, CascadeWhere, MockCollectionConfig, MockConfig, RecordsConfig, WorldConfig,
};
use crate::config::serve::{Behaviour, ValidationMode};
use crate::config::{
    FieldOverride, MatchConfig, NumberRange, ResponseConfig, ServeConfig, ShapedOverride,
};
use crate::consolidator::MockConsolidator;
use crate::core::World;
use crate::core::world::store::Records;
use crate::engine::{MockMatcher, MockRegistry};
use crate::recorder::RecordedInteraction;
use crate::spec::bind::rest::paging::Pagination;
use entities::{Api, Link, Role};
use replay::{Outcome, Unit};
use traffic::Exchange;

/// What to learn, and what to call it.
#[derive(Debug, Clone, Default)]
pub struct LearnOptions {
    /// The name of the files, instead of one that is made from the host.
    pub name: Option<String>,
    /// Learn the traffic to these hosts and their subdomains only.
    pub domains: Vec<String>,
}

/// A file that was learned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LearnedFile {
    pub name: String,
    pub content: Vec<u8>,
}

/// What came of it.
#[derive(Debug, Clone, Default)]
pub struct Learned {
    pub files: Vec<LearnedFile>,
    pub report: Report,
}

/// What was learned of the traffic, and what was not.
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Report {
    pub apis: Vec<LearnedApi>,
    /// Requests that were read.
    pub requests: usize,
    /// Requests that are part of a page and not of an API.
    pub assets: usize,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LearnedApi {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
    pub entities: Vec<LearnedEntity>,
    pub operations: Vec<LearnedOperation>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LearnedEntity {
    pub name: String,
    pub key: String,
    /// Records of the recording.
    pub records: usize,
    /// How many there are, with those that are made up.
    pub count: usize,
    /// Fields that refer to another entity, with its name.
    pub links: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum AnsweredBy {
    /// The world, which remembers what is changed.
    World,
    /// The recording, which answers the same each time.
    Recording,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LearnedOperation {
    pub method: String,
    pub path: String,
    /// Query parameters that it is only this for.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub query: Vec<String>,
    pub answered_by: AnsweredBy,
    pub does: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub entity: Option<String>,
    pub requests: usize,
    /// Requests that are answered as they were recorded.
    pub right: usize,
    /// Errors in the recording that nothing answers with now.
    #[serde(skip_serializing_if = "is_zero")]
    pub refused: usize,
    /// Why the world does not answer it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[allow(clippy::trivially_copy_pass_by_ref, reason = "serde asks for it")]
fn is_zero(number: &usize) -> bool {
    *number == 0
}

impl Report {
    fn operations(&self) -> impl Iterator<Item = &LearnedOperation> {
        self.apis.iter().flat_map(|api| &api.operations)
    }

    /// Requests that are answered as they were recorded, of those that can be.
    #[must_use]
    pub fn replayed(&self) -> (usize, usize) {
        self.operations().fold((0, 0), |(right, all), operation| {
            (
                right + operation.right,
                all + operation.requests - operation.refused,
            )
        })
    }

    /// Requests that the world answers.
    #[must_use]
    pub fn remembered(&self) -> usize {
        self.operations()
            .filter(|operation| operation.answered_by == AnsweredBy::World)
            .map(|operation| operation.requests)
            .sum()
    }
}

/// Learn the APIs that a recording has the traffic of.
pub async fn learn(
    interactions: &[RecordedInteraction],
    options: &LearnOptions,
) -> crate::Result<Learned> {
    let mut kept: Vec<&RecordedInteraction> = Vec::new();
    let mut assets = 0;
    for interaction in interactions {
        let origin = interaction.request.origin.as_deref();
        let host = origin.map(|origin| origin.split_once("://").map_or(origin, |(_, host)| host));
        if !options.domains.is_empty()
            && !host.is_some_and(|host| options.domains.iter().any(|known| is_host(known, host)))
        {
            continue;
        }
        // A request that was cancelled has a status of `-1` or `0`, and no answer.
        let is_answered = (200..600).contains(&interaction.response.status);
        if is_asset(interaction) {
            assets += 1;
        } else if is_answered && !interaction.request.method.eq_ignore_ascii_case("OPTIONS") {
            kept.push(interaction);
        }
    }
    kept.sort_by_key(|interaction| interaction.timestamp);
    if kept.is_empty() {
        return Err(crate::mp_err!(
            "there is no traffic to learn from: {} requests, {assets} of them for parts of a page",
            interactions.len()
        ));
    }

    let mut origins: BTreeMap<Option<&str>, Vec<RecordedInteraction>> = BTreeMap::new();
    for interaction in &kept {
        let origin = interaction.request.origin.as_deref();
        origins
            .entry(origin)
            .or_default()
            .push((*interaction).clone());
    }
    let is_one = origins.len() == 1;
    let mut learned = Learned {
        report: Report {
            requests: interactions.len(),
            assets,
            ..Report::default()
        },
        ..Learned::default()
    };
    let mut names: BTreeSet<String> = BTreeSet::new();
    let mut entities: BTreeSet<String> = BTreeSet::new();
    for (origin, traffic) in origins {
        let mut name = match (&options.name, origin) {
            (Some(name), _) if is_one => name.clone(),
            (Some(name), origin) => format!("{name}-{}", name_of(origin)),
            (None, origin) => name_of(origin),
        };
        if names.contains(&name) {
            let host = origin.and_then(|origin| origin.split_once("://"));
            let first = host.and_then(|(_, host)| host.split('.').next());
            name = format!("{name}-{}", first.unwrap_or("2"));
        }
        while !names.insert(name.clone()) {
            name.push_str("-2");
        }
        // One server is whichever a client calls. With more of them it matters which.
        let origin = origin.filter(|_| !is_one);
        let api = Box::pin(learn_api(&name, origin, &traffic, &mut entities)).await?;
        learned.files.extend(api.files);
        learned.report.apis.push(api.api);
    }
    Ok(learned)
}

fn is_host(domain: &str, host: &str) -> bool {
    let name = host.split_once(':').map_or(host, |(name, _)| name);
    host == domain
        || name
            .strip_suffix(domain)
            .is_some_and(|rest| rest.is_empty() || rest.ends_with('.'))
}

/// What a page is made of. Those are files, and no API answers with them.
fn is_asset(interaction: &RecordedInteraction) -> bool {
    let kind = interaction.response.header("content-type").unwrap_or("");
    interaction.request.method.eq_ignore_ascii_case("GET")
        && [
            "text/html",
            "text/css",
            "javascript",
            "image/",
            "font",
            "audio/",
            "video/",
            "wasm",
        ]
        .iter()
        .any(|part| kind.contains(part))
}

/// `https://api.example.com` is `example`.
fn name_of(origin: Option<&str>) -> String {
    let host = origin
        .and_then(|origin| origin.split_once("://"))
        .map_or("", |(_, host)| host.split(':').next().unwrap_or(host));
    let is_address = host.starts_with('[')
        || host.chars().all(|c| c.is_ascii_digit() || c == '.')
        || host == "localhost";
    if is_address {
        return "api".to_string();
    }
    let parts: Vec<&str> = host.split('.').collect();
    let known = parts
        .get(..parts.len().saturating_sub(1))
        .unwrap_or_default()
        .iter()
        .rfind(|part| part.len() > 3)
        .or_else(|| parts.first());
    known.map_or_else(|| "api".to_string(), |part| part.to_ascii_lowercase())
}

struct OneApi {
    api: LearnedApi,
    files: Vec<LearnedFile>,
}

async fn learn_api(
    name: &str,
    origin: Option<&str>,
    traffic: &[RecordedInteraction],
    taken: &mut BTreeSet<String>,
) -> crate::Result<OneApi> {
    let exchanges: Vec<Exchange<'_>> = traffic
        .iter()
        .enumerate()
        .filter_map(|(at, interaction)| Exchange::read(at, interaction))
        .collect();
    let templates = traffic::templates(&exchanges);
    let mut api = Api::read(&exchanges, &templates);
    // All APIs of a directory share one world.
    for entity in &mut api.entities {
        if taken.contains(&entity.name) {
            entity.name = format!("{}{}", traffic::type_name(name), entity.name);
        }
        taken.insert(entity.name.clone());
    }

    let paging = Pagination::of(&crate::profile::DefaultProfile);
    let mut turns: Vec<(usize, Unit)> = Vec::new();
    for (at, operation) in api.operations.iter().enumerate() {
        for place in &operation.asked {
            if let Some(exchange) = exchanges.get(*place) {
                turns.push((*place, replay::unit_of(at, exchange, &paging)));
            }
        }
    }
    turns.sort();

    let document = document::write(name, &api, &exchanges);
    let names = Names::of(name);
    let world = world_of(&names, &api);

    // What fails takes with it what was answered right because of it: a record
    // that is not made is not found either. So until nothing more fails.
    let mut left_out: BTreeSet<Unit> = turns
        .iter()
        .filter(|(_, unit)| {
            api.operations
                .get(unit.0)
                .is_none_or(|operation| operation.role == Role::Other)
        })
        .map(|(_, unit)| unit.clone())
        .collect();
    let mut reasons: BTreeMap<Unit, String> = BTreeMap::new();
    while !api.entities.is_empty() {
        let served = collection(&names, origin, Some(world.clone()), Vec::new(), &api);
        let matcher = load(&names, &document, served, &[]).await?;
        let outcomes = replay::replay(&matcher, &api, &exchanges, &turns, &left_out).await;
        let failed: Vec<(Unit, String)> = outcomes
            .iter()
            .filter(|(_, outcome)| !outcome.holds())
            .map(|(unit, outcome)| (unit.clone(), outcome.reason.clone().unwrap_or_default()))
            .collect();
        // Only errors that a world has no reason for.
        let silent: Vec<Unit> = turns
            .iter()
            .map(|(_, unit)| unit)
            .filter(|unit| !left_out.contains(*unit) && !outcomes.contains_key(*unit))
            .cloned()
            .collect();
        if failed.is_empty() && silent.is_empty() {
            break;
        }
        left_out.extend(silent);
        for (unit, reason) in failed {
            left_out.insert(unit.clone());
            reasons.insert(unit, reason);
        }
    }

    let remembers = turns.iter().any(|(_, unit)| !left_out.contains(unit));
    let world = remembers.then_some(world);

    // Once more, with the recorded answers beside it: neither may get in the
    // way of the other. Answers that a pattern gets wrong are kept one by one.
    let mut one_by_one: BTreeSet<Unit> = BTreeSet::new();
    let (all, files, last) = loop {
        let scoped = origin.is_some();
        let (recorded, files) =
            recorded_mocks(traffic, &exchanges, &turns, &left_out, &one_by_one, scoped)?;
        let all = collection(&names, origin, world.clone(), recorded, &api);
        let matcher = load(&names, &document, all.clone(), &files).await?;
        let last = replay::replay(&matcher, &api, &exchanges, &turns, &BTreeSet::new()).await;
        let known = one_by_one.len();
        let wrong = last.iter().filter(|(_, outcome)| outcome.wrong > 0);
        one_by_one.extend(
            wrong
                .map(|(unit, _)| unit)
                .filter(|unit| left_out.contains(*unit))
                .cloned(),
        );
        if one_by_one.len() == known {
            break (all, files, last);
        }
    };

    let report = report(
        name, origin, &api, &exchanges, &turns, &left_out, &reasons, &last,
    );
    let mut written = vec![LearnedFile {
        name: names.mocks.clone(),
        content: written_mocks(&names, all)?,
    }];
    if world.is_some() {
        written.push(LearnedFile {
            name: names.document.clone(),
            content: signed(&crate::yaml::to_string(&document)?),
        });
        written.push(LearnedFile {
            name: names.records.clone(),
            content: signed(&crate::yaml::to_string(&records_of(&api))?),
        });
    }
    written.extend(
        files
            .into_iter()
            .map(|(name, content)| LearnedFile { name, content }),
    );
    Ok(OneApi {
        api: report,
        files: written,
    })
}

struct Names {
    mocks: String,
    document: String,
    records: String,
    id: String,
}

impl Names {
    fn of(name: &str) -> Self {
        Self {
            mocks: format!("{name}.yaml"),
            document: format!("{name}.openapi.yaml"),
            records: format!("{name}.records.yaml"),
            id: name.to_string(),
        }
    }
}

/// The records as they were when the recording began.
fn records_of(api: &Api) -> Records {
    api.entities
        .iter()
        .map(|entity| {
            let records = entity
                .order
                .iter()
                .filter_map(|key| entity.records.get(key))
                .map(|record| {
                    let mut ordered = JsonMap::new();
                    for field in &entity.fields {
                        if let Some(value) = record.get(field) {
                            ordered.insert(field.clone(), value.clone());
                        }
                    }
                    ordered
                })
                .collect();
            (entity.name.clone(), records)
        })
        .collect()
}

fn world_of(names: &Names, api: &Api) -> WorldConfig {
    let mut counts = BTreeMap::new();
    let mut fields = BTreeMap::new();
    for entity in &api.entities {
        if entity.records.len() >= entity.total {
            // Also none, where nothing is there until somebody makes it.
            if entity.records.is_empty() {
                counts.insert(entity.name.clone(), 0);
            }
            continue;
        }
        counts.insert(entity.name.clone(), entity.total);
        // The others are made up, and look like the ones that were seen.
        for field in &entity.fields {
            if *field == entity.key || entity.links.contains_key(field) {
                continue;
            }
            let held: Vec<&JsonValue> = entity
                .records
                .values()
                .filter_map(|record| record.get(field))
                .filter(|value| !value.is_null())
                .collect();
            if held.len() < 3 || !held.iter().all(|value| value.is_number()) {
                continue;
            }
            let numbers = held.iter().filter_map(|value| value.as_f64());
            let (min, max) = numbers.fold((f64::MAX, f64::MIN), |(min, max), number| {
                (min.min(number), max.max(number))
            });
            let range = NumberRange {
                min: Some(min),
                max: Some(max),
            };
            let is_whole = held.iter().all(|value| value.is_i64());
            fields.insert(
                format!("{}.{field}", entity.name),
                FieldOverride::Shaped(if is_whole {
                    ShapedOverride::Int(range)
                } else {
                    ShapedOverride::Float(range)
                }),
            );
        }
    }
    WorldConfig {
        schemas: vec![names.document.clone()],
        records: Some(RecordsConfig::Inline(records_of(api))),
        counts: (!counts.is_empty()).then_some(counts),
        fields: (!fields.is_empty()).then_some(fields),
        cascade_delete: Some(CascadeDelete::Some(CascadeWhere::Required)),
        ..WorldConfig::default()
    }
}

fn collection(
    names: &Names,
    origin: Option<&str>,
    world: Option<WorldConfig>,
    mut mocks: Vec<MockConfig>,
    api: &Api,
) -> MockCollectionConfig {
    if world.is_some() && !api.entities.is_empty() {
        mocks.insert(
            0,
            MockConfig {
                id: names.id.as_str().into(),
                match_config: Some(MatchConfig {
                    urls: vec![origin.unwrap_or("/").to_string()],
                    ..MatchConfig::default()
                }),
                serve: Some(ServeConfig::Explicit {
                    protocol: "rest".to_string(),
                    schema: Some(names.document.clone()),
                    // Requests are not refused for what a few examples lack.
                    behaviour: Behaviour {
                        validate: ValidationMode::Off,
                        ..Behaviour::default()
                    },
                    mcp: None,
                }),
                ..MockConfig::default()
            },
        );
    }
    MockCollectionConfig {
        enabled: true,
        mocks,
        world,
        ..MockCollectionConfig::default()
    }
}

/// A world of its own with what was learned in it.
async fn load(
    names: &Names,
    document: &JsonValue,
    mut collection: MockCollectionConfig,
    files: &[BodyFile],
) -> crate::Result<MockMatcher> {
    let registry = MockRegistry::isolated();
    let world: &Arc<World> = registry.world();
    if let Some(config) = &mut collection.world {
        // It is not in a file yet.
        config.schemas.clear();
        let path = PathBuf::from(&names.document);
        crate::spec::source::load_schema(&document.to_string(), &path, world, false)?;
    }
    for mock in &mut collection.mocks {
        mock.delay = None;
        if let Some(ResponseConfig::Structured { body, file, .. }) = &mut mock.response_config
            && let Some((_, held)) = files.iter().find(|(name, _)| file.as_ref() == Some(name))
            && let Ok(text) = std::str::from_utf8(held)
        {
            *body = Some(text.to_string());
            *file = None;
        }
    }
    registry
        .load_collection(collection, Path::new(&names.mocks))
        .await?;
    Ok(MockMatcher::new(registry))
}

type BodyFile = (String, Vec<u8>);

/// Mocks for what the world does not answer.
fn recorded_mocks(
    traffic: &[RecordedInteraction],
    exchanges: &[Exchange<'_>],
    turns: &[(usize, Unit)],
    left_out: &BTreeSet<Unit>,
    one_by_one: &BTreeSet<Unit>,
    is_scoped: bool,
) -> crate::Result<(Vec<MockConfig>, Vec<BodyFile>)> {
    let served: BTreeSet<usize> = turns
        .iter()
        .filter(|(_, unit)| !left_out.contains(unit))
        .map(|(_, unit)| unit.0)
        .collect();
    let read: BTreeSet<usize> = exchanges.iter().map(|exchange| exchange.at).collect();
    // Where the world answers the others of an operation, a mock for one kind
    // of request has to stay what it was: exactly that request.
    let mut exact: Vec<RecordedInteraction> = Vec::new();
    let mut free: Vec<RecordedInteraction> = traffic
        .iter()
        .enumerate()
        .filter(|(at, _)| !read.contains(at))
        .map(|(_, interaction)| interaction.clone())
        .collect();
    for (at, unit) in turns {
        let Some(exchange) = exchanges.get(*at).filter(|_| left_out.contains(unit)) else {
            continue;
        };
        if served.contains(&unit.0) || one_by_one.contains(unit) {
            exact.push(exchange.source.clone());
        } else {
            free.push(exchange.source.clone());
        }
    }
    free.sort_by_key(|interaction| interaction.timestamp);

    let (exact, mut files) = crate::recorder::mocks_of(&exact, 1, true, Some(is_scoped));
    let first = exact.len() + 1;
    let (free, more) = crate::recorder::mocks_of(&free, first, true, Some(is_scoped));
    files.extend(more);
    files.sort_unstable();
    files.dedup();
    let mut mocks = exact;
    if !free.is_empty() {
        let merged = MockConsolidator::new().consolidate(MockCollectionConfig {
            enabled: true,
            mocks: free,
            ..MockCollectionConfig::default()
        })?;
        mocks.extend(merged.mocks);
    }
    Ok((mocks, files))
}

#[allow(clippy::too_many_arguments, reason = "all that was found out, once")]
fn report(
    name: &str,
    origin: Option<&str>,
    api: &Api,
    exchanges: &[Exchange<'_>],
    turns: &[(usize, Unit)],
    left_out: &BTreeSet<Unit>,
    reasons: &BTreeMap<Unit, String>,
    outcomes: &BTreeMap<Unit, Outcome>,
) -> LearnedApi {
    let mut counted: BTreeMap<&Unit, (usize, usize)> = BTreeMap::new();
    for (at, unit) in turns {
        let (requests, refused) = counted.entry(unit).or_default();
        *requests += 1;
        *refused += usize::from(
            !left_out.contains(unit)
                && exchanges
                    .get(*at)
                    .is_some_and(|held| !replay::is_answerable(held)),
        );
    }
    let operations = counted
        .into_iter()
        .filter_map(|(unit, (requests, refused))| {
            let operation = api.operations.get(unit.0)?;
            let is_recorded = left_out.contains(unit);
            let shows_records = || {
                operation
                    .asked
                    .iter()
                    .filter_map(|at| exchanges.get(*at))
                    .any(replay::shows_records)
            };
            let reason = is_recorded.then(|| match reasons.get(unit) {
                Some(reason) => reason.clone(),
                None if operation.method != "GET" => {
                    "what it does to a record does not show".to_string()
                }
                None if shows_records() => {
                    "its records are of nothing else that is known".to_string()
                }
                None => "it is about no record".to_string(),
            });
            Some(LearnedOperation {
                method: operation.method.clone(),
                path: document::path_in_document(api, operation),
                query: unit.1.iter().cloned().collect(),
                answered_by: if is_recorded {
                    AnsweredBy::Recording
                } else {
                    AnsweredBy::World
                },
                does: match &operation.role {
                    Role::List => "list",
                    Role::Get => "get",
                    Role::Single(_) if operation.method == "GET" => "get",
                    Role::Create => "create",
                    Role::Update | Role::Single(_) => "update",
                    Role::Delete => "delete",
                    Role::Action(_) => "action",
                    Role::Other => "other",
                },
                entity: api
                    .entity(operation.entity)
                    .map(|entity| entity.name.clone()),
                requests,
                right: outcomes.get(unit).map_or(0, |outcome| outcome.right),
                refused,
                reason,
            })
        })
        .collect();
    LearnedApi {
        name: name.to_string(),
        origin: origin.map(str::to_string),
        entities: api
            .entities
            .iter()
            .map(|entity| LearnedEntity {
                name: entity.name.clone(),
                key: entity.key.clone(),
                records: entity.records.len(),
                count: entity.total.max(entity.records.len()),
                links: entity
                    .links
                    .iter()
                    .filter_map(|(field, link)| {
                        let (Link::Key(target) | Link::Record(target, _)) = link;
                        Some((field.clone(), api.entities.get(*target)?.name.clone()))
                    })
                    .collect(),
            })
            .collect(),
        operations,
    }
}

fn written_mocks(names: &Names, mut all: MockCollectionConfig) -> crate::Result<Vec<u8>> {
    if let Some(world) = &mut all.world {
        world.records = Some(RecordsConfig::File(names.records.clone()));
    }
    Ok(signed(&crate::yaml::to_string(&all)?))
}

const SIGNATURE: &str = "# Learned by ferrimock, sha256 ";

/// The text with a line before it that says whether anybody changed it.
fn signed(text: &str) -> Vec<u8> {
    format!("{SIGNATURE}{}\n{text}", digest(text)).into_bytes()
}

fn digest(text: &str) -> String {
    use sha2::{Digest as _, Sha256};
    use std::fmt::Write as _;

    let mut written = String::new();
    for byte in Sha256::digest(text.as_bytes()).iter().take(12) {
        let _ = write!(written, "{byte:02x}");
    }
    written
}

/// Whether a file is as [`learn`] wrote it. Nobody loses anything if such a
/// file is written again.
#[must_use]
pub fn is_untouched(content: &str) -> bool {
    content
        .strip_prefix(SIGNATURE)
        .and_then(|rest| rest.split_once('\n'))
        .is_some_and(|(signed, text)| signed.trim() == digest(text))
}
