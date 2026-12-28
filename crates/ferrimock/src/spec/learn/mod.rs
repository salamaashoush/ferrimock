//! From traffic to a backend that remembers.
//!
//! A recording holds answers. What answers a client that does something else is
//! the API behind them: which things it has, how they belong together, what is
//! done to them. That is read off the traffic here and written down as types,
//! the records that were seen, and what is served where: the same as anybody
//! would write by hand. A request that creates something is then followed by one
//! that finds it.
//!
//! Nothing here is taken on trust. The recording is replayed against what was
//! learned, and an operation that does not answer as it did is served from the
//! recording instead. The [`Report`] says which is which, and why.

mod compact;
mod document;
mod entities;
mod replay;
mod states;
mod traffic;

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde::Serialize;
use serde_json::{Map as JsonMap, Value as JsonValue};

use crate::config::parser::{
    CascadeDelete, CascadeWhere, MockCollectionConfig, MockConfig, RecordsConfig, WorldConfig,
};
use crate::config::{Body, FieldOverride, NumberRange, ShapedOverride, typescript};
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
    pub language: Language,
}

/// What the files are written in.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Language {
    /// `records.ts` and `handlers.ts`, with the records in `seed.json`.
    #[default]
    TypeScript,
    /// One mock file, with its records in another.
    Yaml,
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
    pub machines: Vec<LearnedMachine>,
}

/// Where the state of a record may lead.
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LearnedMachine {
    /// `Order.status`
    pub field: String,
    /// `{ open: { pay: paid }, paid: {} }`
    pub states: JsonValue,
    /// `pay` in `shipped`, which was refused in the recording.
    pub refused: Vec<String>,
    /// The same for what nobody has tried, and what is refused as well.
    pub guessed: Vec<String>,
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

/// Learn the APIs that recordings have the traffic of.
///
/// A server changes between two recordings, and nobody sees how. So each is
/// replayed against the records that it began with, and what was learned has
/// those of all of them.
pub async fn learn(
    recordings: &[Vec<RecordedInteraction>],
    options: &LearnOptions,
) -> crate::Result<Learned> {
    let first =
        |recording: &&Vec<RecordedInteraction>| recording.iter().map(|held| held.timestamp).min();
    let mut ordered: Vec<&Vec<RecordedInteraction>> = recordings.iter().collect();
    ordered.sort_by_key(first);
    let sessions = ordered.iter().enumerate();
    let interactions = sessions.flat_map(|(at, held)| held.iter().map(move |one| (at, one)));
    let mut kept: Vec<(usize, &RecordedInteraction)> = Vec::new();
    let (mut assets, mut requests) = (0, 0);
    for (session, interaction) in interactions {
        requests += 1;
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
            kept.push((session, interaction));
        }
    }
    kept.sort_by_key(|(session, interaction)| (*session, interaction.timestamp));
    if kept.is_empty() {
        return Err(crate::mp_err!(
            "there is no traffic to learn from: {requests} requests, {assets} of them for parts of a \
             page"
        ));
    }

    let mut origins: BTreeMap<Option<&str>, Vec<(usize, RecordedInteraction)>> = BTreeMap::new();
    for (session, interaction) in &kept {
        let origin = interaction.request.origin.as_deref();
        origins
            .entry(origin)
            .or_default()
            .push((*session, (*interaction).clone()));
    }
    let is_one = origins.len() == 1;
    let mut learned = Learned {
        report: Report {
            requests,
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
        let is_alone = is_one && options.name.is_none();
        let names = Names::of(&name, is_alone, options.language);
        let api = Box::pin(learn_api(&names, origin, &traffic, &mut entities)).await?;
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
    names: &Names,
    origin: Option<&str>,
    traffic: &[(usize, RecordedInteraction)],
    taken: &mut BTreeSet<String>,
) -> crate::Result<OneApi> {
    let exchanges: Vec<Exchange<'_>> = traffic
        .iter()
        .enumerate()
        .filter_map(|(at, (session, interaction))| Exchange::read(at, *session, interaction))
        .collect();
    let templates = traffic::templates(&exchanges);
    let mut api = Api::read(&exchanges, &templates);
    // All APIs of a directory share one world.
    for entity in &mut api.entities {
        if taken.contains(&entity.name) {
            entity.name = format!("{}{}", traffic::type_name(&names.id), entity.name);
        }
        taken.insert(entity.name.clone());
    }
    let last = traffic.last().map_or(0, |(session, _)| *session);
    let sessions: Vec<Api> = (0..=last).map(|at| api.during(at, &exchanges)).collect();
    api.unite(&sessions);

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

    let document = document::write(&names.id, &api, &exchanges);
    let machines = states::read(&api, &sessions, &document, &exchanges);
    let compact = compact::write(&api, &document, &machines);
    let world = world_of(&compact, &machines, &api);
    // Operations that a refusal is an answer of, and not an accident.
    let refusing: BTreeSet<usize> = machines
        .iter()
        .flat_map(|machine| machine.operations.iter().copied())
        .collect();

    // What fails takes with it what was answered right because of it: a record
    // that is not made is not found either. So until nothing more fails.
    let mut left_out: BTreeSet<Unit> = turns
        .iter()
        .filter(|(_, unit)| {
            !compact
                .mounts
                .iter()
                .any(|mount| mount.operations.contains(&unit.0))
        })
        .map(|(_, unit)| unit.clone())
        .collect();
    let mut reasons: BTreeMap<Unit, String> = BTreeMap::new();
    let replayed = async |mocks: Vec<MockConfig>,
                          files: &[BodyFile],
                          turns: &[(usize, Unit)],
                          left_out: &BTreeSet<Unit>|
           -> crate::Result<BTreeMap<Unit, Outcome>> {
        let mut outcomes: BTreeMap<Unit, Outcome> = BTreeMap::new();
        for (session, then) in sessions.iter().enumerate() {
            let is_of_it = |at: usize| {
                exchanges
                    .get(at)
                    .is_some_and(|held| held.session == session)
            };
            let turns = turns.iter().filter(|(at, _)| is_of_it(*at)).cloned();
            let turns: Vec<(usize, Unit)> = turns.collect();
            if turns.is_empty() {
                continue;
            }
            let world = (!api.entities.is_empty()).then(|| world_of(&compact, &machines, then));
            let matcher = load(names, collection(world, mocks.clone()), files).await?;
            let replayed = replay::Replayed {
                turns: &turns,
                left_out,
                refusing: &refusing,
            };
            for (unit, outcome) in replay::replay(&matcher, then, &exchanges, &replayed).await {
                outcomes.entry(unit).or_default().add(outcome);
            }
        }
        Ok(outcomes)
    };
    while !api.entities.is_empty() {
        let mocks = served(names, origin, &compact, &api, &turns, &left_out);
        let outcomes = replayed(mocks, &[], &turns, &left_out).await?;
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

    // What is repeated is what was last answered, where recordings differ.
    let superseded = superseded(traffic, &exchanges, &turns, &left_out);
    let is_current = |(at, _): &&(usize, Unit)| {
        let place = exchanges.get(*at).map(|exchange| exchange.at);
        !place.is_some_and(|place| superseded.contains(&place))
    };
    let turns: Vec<(usize, Unit)> = turns.iter().filter(is_current).cloned().collect();

    // Once more, with the recorded answers beside it: neither may get in the
    // way of the other. Answers that a pattern gets wrong are kept one by one.
    let mut one_by_one: BTreeSet<Unit> = BTreeSet::new();
    let (all, files, last) = loop {
        let scoped = origin.is_some();
        // Each of several servers has files of its own, which are served together.
        let prefix = if scoped {
            format!("{}-recorded-", names.id)
        } else {
            "recorded-".to_string()
        };
        let (recorded, files) = recorded_mocks(
            traffic,
            &exchanges,
            &turns,
            &left_out,
            &one_by_one,
            &superseded,
            scoped,
            &prefix,
        );
        let mut mocks = served(names, origin, &compact, &api, &turns, &left_out);
        mocks.extend(recorded);
        let last = replayed(mocks.clone(), &files, &turns, &BTreeSet::new()).await?;
        let all = collection(world.clone(), mocks);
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

    let mut report = report(
        &names.id, origin, &api, &exchanges, &turns, &left_out, &reasons, &last, &refusing,
    );
    if world.is_some() {
        report.machines = machines.iter().map(learned_machine).collect();
    }
    let mut written = names.write(all, origin)?;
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

/// What the files of an API are called.
struct Names {
    language: Language,
    /// Nothing, where there is only one API.
    prefix: String,
    id: String,
}

impl Names {
    fn of(name: &str, is_alone: bool, language: Language) -> Self {
        Self {
            language,
            prefix: if is_alone && language == Language::TypeScript {
                String::new()
            } else {
                format!("{name}.")
            },
            id: name.to_string(),
        }
    }

    fn file(&self, name: &str) -> String {
        format!("{}{name}", self.prefix)
    }

    /// The collection as files.
    fn write(
        &self,
        mut all: MockCollectionConfig,
        origin: Option<&str>,
    ) -> crate::Result<Vec<LearnedFile>> {
        let file = |name: String, content: String| LearnedFile {
            name,
            content: content.into_bytes(),
        };
        if self.language == Language::TypeScript {
            let script = typescript::write(all, origin, |name| self.file(name));
            let mut files = Vec::new();
            for (name, content) in script.files {
                files.push(file(name, content));
            }
            if !script.rest.is_empty() {
                // What no handler can say is a mock in a file, beside them.
                let rest = collection(None, script.rest);
                files.push(file(
                    self.file("recorded.yaml"),
                    crate::yaml::to_string(&rest)?,
                ));
            }
            return Ok(files);
        }
        let mut files = Vec::new();
        if let Some(world) = &mut all.world
            && let Some(RecordsConfig::Inline(records)) = &world.records
        {
            let name = self.file("records.yaml");
            files.push(file(name.clone(), crate::yaml::to_string(records)?));
            world.records = Some(RecordsConfig::File(name));
        }
        files.push(file(self.file("yaml"), crate::yaml::to_string(&all)?));
        Ok(files)
    }
}

fn learned_machine(machine: &states::Machine) -> LearnedMachine {
    let written = |(state, event): &(String, String)| format!("{event} in {state}");
    LearnedMachine {
        field: format!("{}.{}", machine.entity, machine.field),
        states: machine.written(),
        refused: machine.refused.iter().map(written).collect(),
        guessed: machine.guessed().iter().map(written).collect(),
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

fn world_of(compact: &compact::Compact, machines: &[states::Machine], api: &Api) -> WorldConfig {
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
        types: compact.types.clone(),
        relations: compact.relations.clone(),
        states: (!machines.is_empty()).then(|| {
            let states = machines.iter().filter_map(|machine| {
                let field = format!("{}.{}", machine.entity, machine.field);
                Some((field, serde_json::from_value(machine.written()).ok()?))
            });
            states.collect()
        }),
        records: Some(RecordsConfig::Inline(records_of(api))),
        counts: (!counts.is_empty()).then_some(counts),
        fields: (!fields.is_empty()).then_some(fields),
        cascade_delete: Some(CascadeDelete::Some(CascadeWhere::Required)),
        ..WorldConfig::default()
    }
}

/// The mocks that serve the world, without the operations that it gets wrong.
fn served(
    names: &Names,
    origin: Option<&str>,
    compact: &compact::Compact,
    api: &Api,
    turns: &[(usize, Unit)],
    left_out: &BTreeSet<Unit>,
) -> Vec<MockConfig> {
    let kept: BTreeSet<usize> = turns
        .iter()
        .filter(|(_, unit)| !left_out.contains(unit))
        .map(|(_, unit)| unit.0)
        .collect();
    let mut ids: BTreeSet<String> = BTreeSet::new();
    let serving = compact
        .mounts
        .iter()
        .filter_map(|mount| mount.serving(&kept, api));
    serving
        .map(|mut serve| {
            let name = serve.at.rsplit('/').find(|part| !part.is_empty());
            let mut id = match name {
                Some(name) if name.starts_with(':') => serve.what.to_ascii_lowercase(),
                Some(name) => name.to_string(),
                None => names.id.clone(),
            };
            if !ids.insert(id.clone()) {
                id = serve
                    .at
                    .trim_matches('/')
                    .replace([':', '/'], "-")
                    .replace("--", "-");
                ids.insert(id.clone());
            }
            if let Some(origin) = origin {
                id = format!("{}-{id}", names.id);
                serve.at = format!("{origin}{}", serve.at);
            }
            MockConfig {
                id: id.into(),
                serve: Some(Box::new(serve)),
                ..MockConfig::default()
            }
        })
        .collect()
}

fn collection(world: Option<WorldConfig>, mocks: Vec<MockConfig>) -> MockCollectionConfig {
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
    mut collection: MockCollectionConfig,
    files: &[BodyFile],
) -> crate::Result<MockMatcher> {
    let registry = MockRegistry::isolated();
    for mock in &mut collection.mocks {
        mock.delay = None;
        if let Some(response) = &mut mock.response_config
            && let Body::File(file) = &response.body
            && let Some((_, held)) = files.iter().find(|(name, _)| name == file)
            && let Ok(text) = std::str::from_utf8(held)
        {
            response.body = Body::Text(text.to_string());
        }
    }
    registry
        .load_collection(collection, Path::new(&names.file("yaml")))
        .await?;
    Ok(MockMatcher::new(registry))
}

type BodyFile = (String, Vec<u8>);

/// Mocks for what the world does not answer.
fn recorded_mocks(
    traffic: &[(usize, RecordedInteraction)],
    exchanges: &[Exchange<'_>],
    turns: &[(usize, Unit)],
    left_out: &BTreeSet<Unit>,
    one_by_one: &BTreeSet<Unit>,
    superseded: &BTreeSet<usize>,
    is_scoped: bool,
    prefix: &str,
) -> (Vec<MockConfig>, Vec<BodyFile>) {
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
        .filter(|(at, _)| !read.contains(at) && !superseded.contains(at))
        .map(|(_, (_, interaction))| interaction.clone())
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

    let (mut mocks, mut files) =
        crate::recorder::mocks_of(&exact, prefix, 1, true, Some(is_scoped));
    let first = mocks.len() + 1;
    let free = one_of_each(free);
    let (free, more) = crate::recorder::mocks_of(&free, prefix, first, true, Some(is_scoped));
    mocks.extend(free);
    files.extend(more);
    files.sort_unstable();
    files.dedup();
    (mocks, files)
}

/// Places in the traffic of requests that a later recording has as well, for
/// what is only repeated.
fn superseded(
    traffic: &[(usize, RecordedInteraction)],
    exchanges: &[Exchange<'_>],
    turns: &[(usize, Unit)],
    left_out: &BTreeSet<Unit>,
) -> BTreeSet<usize> {
    let served: BTreeSet<usize> = turns
        .iter()
        .filter(|(_, unit)| !left_out.contains(unit))
        .filter_map(|(at, _)| Some(exchanges.get(*at)?.at))
        .collect();
    let asked = |held: &RecordedInteraction| {
        let request = &held.request;
        let url = (request.uri.clone(), request.query.clone());
        (request.method.clone(), url, request.body.clone())
    };
    let repeated = || {
        let all = traffic.iter().enumerate();
        all.filter(|(at, _)| !served.contains(at))
    };
    let mut last: BTreeMap<_, usize> = BTreeMap::new();
    for (_, (session, held)) in repeated() {
        last.insert(asked(held), *session);
    }
    repeated()
        .filter(|(_, (session, held))| last.get(&asked(held)).is_some_and(|last| last > session))
        .map(|(at, _)| at)
        .collect()
}

/// Without requests that got the answer of one before, whatever they sent.
///
/// Where every request to a URL is answered alike, what it sends does not
/// matter, and a client that sends something new gets that answer as well.
fn one_of_each(requests: Vec<RecordedInteraction>) -> Vec<RecordedInteraction> {
    let url_of = |held: &RecordedInteraction| {
        let request = &held.request;
        (
            request.method.clone(),
            request.uri.clone(),
            request.query.clone(),
        )
    };
    let answer_of = |held: &RecordedInteraction| (held.response.status, held.response.body.clone());
    let mut answers: BTreeMap<_, BTreeSet<_>> = BTreeMap::new();
    for held in &requests {
        answers
            .entry(url_of(held))
            .or_default()
            .insert(answer_of(held));
    }
    let mut seen = BTreeSet::new();
    let mut kept = Vec::new();
    for held in requests {
        let url = url_of(&held);
        let is_alike = answers.get(&url).is_some_and(|answers| answers.len() == 1);
        if !is_alike || seen.insert(url) {
            kept.push(held);
        }
    }
    kept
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
    refusing: &BTreeSet<usize>,
) -> LearnedApi {
    let mut counted: BTreeMap<&Unit, (usize, usize)> = BTreeMap::new();
    for (at, unit) in turns {
        let (requests, refused) = counted.entry(unit).or_default();
        *requests += 1;
        *refused += usize::from(
            !left_out.contains(unit)
                && exchanges
                    .get(*at)
                    .is_some_and(|held| !replay::is_answerable(held, refusing.contains(&unit.0))),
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
        machines: Vec::new(),
    }
}
