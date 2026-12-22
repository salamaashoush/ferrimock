//! Holds conformance checking and learning to servers whose behaviour is known.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic
)]

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt::Write as _;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post};
use axum::{Json, Router};
use ferrimock::config::MockCollectionConfig;
use ferrimock::engine::MockRegistry;
use ferrimock_verify::{
    CheckConfig, CheckReport, ConformanceOptions, LearnedMachine, ReproFormat, check_conformance,
    export_repro, learn_machine,
};
use proptest::prelude::*;
use proptest::test_runner::TestRunner;
use serde_json::{Value, json};

/// What a server does: `moves[state][event]` is where an accepted event leads.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Behaviour {
    moves: Vec<Vec<Option<usize>>>,
    shown: Vec<usize>,
}

impl Behaviour {
    fn events(&self) -> usize {
        self.moves[0].len()
    }

    /// Whether no sequence of requests tells the two apart.
    fn equals(&self, other: &Self) -> bool {
        let mut seen = BTreeSet::from([(0, 0)]);
        let mut open = VecDeque::from([(0, 0)]);
        while let Some((a, b)) = open.pop_front() {
            if self.shown[a] != other.shown[b] {
                return false;
            }
            for event in 0..self.events() {
                match (self.moves[a][event], other.moves[b][event]) {
                    (Some(a), Some(b)) => {
                        if seen.insert((a, b)) {
                            open.push_back((a, b));
                        }
                    }
                    (None, None) => {}
                    _ => return false,
                }
            }
        }
        true
    }

    /// Distinguishable reachable states.
    fn size(&self) -> usize {
        let mut reached = vec![0];
        let mut at = 0;
        while at < reached.len() {
            for next in self.moves[reached[at]].iter().flatten() {
                if !reached.contains(next) {
                    reached.push(*next);
                }
            }
            at += 1;
        }
        let from = |start: usize| {
            // `equals` starts at 0, so swap `start` there.
            let swap = |s: usize| match s {
                0 => start,
                s if s == start => 0,
                s => s,
            };
            Self {
                moves: (0..self.moves.len())
                    .map(|s| self.moves[swap(s)].iter().map(|to| to.map(swap)).collect())
                    .collect(),
                shown: (0..self.shown.len()).map(|s| self.shown[swap(s)]).collect(),
            }
        };
        let mut classes: Vec<Self> = Vec::new();
        for state in reached {
            let own = from(state);
            if !classes.iter().any(|c| c.equals(&own)) {
                classes.push(own);
            }
        }
        classes.len()
    }

    fn yaml(&self) -> String {
        let mut out = String::from("name: generated\nmachines:\n  thing:\n    states:\n");
        for (state, moves) in self.moves.iter().enumerate() {
            let edges: Vec<String> = moves
                .iter()
                .enumerate()
                .filter_map(|(event, to)| Some(format!("e{event}: m{}", (*to)?)))
                .collect();
            let _ = writeln!(
                out,
                "      - {{ name: m{state}, on: {{ {} }} }}",
                edges.join(", ")
            );
        }
        let names: Vec<String> = self
            .shown
            .iter()
            .enumerate()
            .map(|(state, shown)| format!("m{state}: s{shown}"))
            .collect();
        let _ = writeln!(
            out,
            "conformance:\n  thing:\n    create: {{ POST: /things }}\n    observe: {{ GET: '/things/{{id}}', states: {{ {} }} }}\n    delete: {{ DELETE: '/things/{{id}}' }}\n    events:",
            names.join(", ")
        );
        for event in 0..self.events() {
            let _ = writeln!(out, "      e{event}: {{ POST: '/things/{{id}}/e{event}' }}");
        }
        out
    }
}

#[derive(Default)]
struct Shop {
    things: BTreeMap<String, usize>,
    created: usize,
    /// Requests to anything this server did not hand out in this run.
    strangers: Vec<String>,
}

type Shared = Arc<(Behaviour, Mutex<Shop>)>;

async fn serve(app: Router) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    url
}

/// Serves `behaviour`, next to an instance that belongs to somebody else.
async fn start(behaviour: Behaviour) -> (String, Shared) {
    let shop = Shop {
        things: BTreeMap::from([("someone-elses".to_string(), 0)]),
        ..Shop::default()
    };
    let shared: Shared = Arc::new((behaviour, Mutex::new(shop)));
    let app = Router::new()
        .route(
            "/things",
            post(|State(s): State<Shared>| async move {
                let mut shop = s.1.lock().unwrap();
                shop.created += 1;
                let id = format!("t{}", shop.created);
                shop.things.insert(id.clone(), 0);
                (StatusCode::CREATED, Json(json!({ "id": id })))
            }),
        )
        .route(
            "/things/{id}",
            get(
                |State(s): State<Shared>, Path(id): Path<String>| async move {
                    let mut shop = s.1.lock().unwrap();
                    match shop.things.get(&id).copied() {
                        Some(state) if id != "someone-elses" => {
                            let status = format!("s{}", s.0.shown[state]);
                            (StatusCode::OK, Json(json!({ "id": id, "status": status })))
                        }
                        _ => {
                            shop.strangers.push(id);
                            (StatusCode::NOT_FOUND, Json(json!({})))
                        }
                    }
                },
            )
            .delete(
                |State(s): State<Shared>, Path(id): Path<String>| async move {
                    let mut shop = s.1.lock().unwrap();
                    if id == "someone-elses" || shop.things.remove(&id).is_none() {
                        shop.strangers.push(id);
                    }
                    StatusCode::NO_CONTENT
                },
            ),
        )
        .route(
            "/things/{id}/{event}",
            post(
                |State(s): State<Shared>, Path((id, event)): Path<(String, String)>| async move {
                    let mut shop = s.1.lock().unwrap();
                    let event: usize = event.trim_start_matches('e').parse().unwrap();
                    let Some(state) = shop.things.get(&id).copied() else {
                        shop.strangers.push(id);
                        return StatusCode::NOT_FOUND;
                    };
                    match s.0.moves[state][event] {
                        Some(next) => {
                            shop.things.insert(id, next);
                            StatusCode::OK
                        }
                        None => StatusCode::CONFLICT,
                    }
                },
            ),
        )
        .with_state(Arc::clone(&shared));
    (serve(app).await, shared)
}

async fn load(yaml: &str) -> (MockRegistry, Vec<MockCollectionConfig>) {
    let registry = MockRegistry::isolated();
    registry.load_yaml_str(yaml).await.unwrap();
    (
        registry,
        vec![MockCollectionConfig::from_yaml(yaml).unwrap()],
    )
}

async fn conform(yaml: &str, options: ConformanceOptions) -> CheckReport {
    let (registry, configs) = load(yaml).await;
    let config = CheckConfig::default();
    check_conformance(&registry, &configs, &[], &options, &config).await
}

async fn learn(yaml: &str, options: ConformanceOptions) -> Result<LearnedMachine, String> {
    let configs = vec![MockCollectionConfig::from_yaml(yaml).unwrap()];
    learn_machine(&configs, &[], &options).await
}

fn at(url: &str) -> ConformanceOptions {
    ConformanceOptions {
        target_url: url.to_string(),
        ..ConformanceOptions::default()
    }
}

fn codes(report: &CheckReport) -> BTreeSet<&str> {
    report.findings.iter().map(|f| f.code.as_str()).collect()
}

fn block_on<T>(work: impl Future<Output = T>) -> T {
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .unwrap()
        .block_on(work)
}

/// Runs `test` on a share of `PROPTEST_CASES`. Every case opens connections, and
/// closed ones keep their port for a while: 1000 cases use up all of macOS's. The
/// `proptest!` macro takes the variable at its word, so it is not an option.
fn check_all<S: Strategy>(cases: S, test: impl Fn(S::Value) -> Result<(), TestCaseError>) {
    let wanted = std::env::var("PROPTEST_CASES")
        .ok()
        .and_then(|n| n.parse::<u32>().ok())
        .map_or(64, |n| (n / 10).clamp(64, 300));
    let config = ProptestConfig {
        cases: wanted,
        failure_persistence: None,
        ..ProptestConfig::default()
    };
    if let Err(why) = TestRunner::new(config).run(&cases, test) {
        panic!("{why}");
    }
}

/// Two workers keep the number of connections down.
fn quiet(url: &str) -> ConformanceOptions {
    ConformanceOptions {
        max_tests: 100_000,
        race_rounds: 0,
        walks: 0,
        workers: 2,
        ..at(url)
    }
}

fn behaviour(states: usize, events: usize, labels: usize) -> impl Strategy<Value = Behaviour> {
    let target = prop_oneof![1 => Just(None), 2 => (0..states).prop_map(Some)];
    let row = proptest::collection::vec(target, events);
    (
        proptest::collection::vec(row, states),
        proptest::collection::vec(0..labels, states),
    )
        .prop_map(|(mut moves, shown)| {
            // A machine only has the events that lead somewhere.
            for event in 0..moves[0].len() {
                if moves.iter().all(|row| row[event].is_none()) {
                    let states = moves.len();
                    moves[event % states][event] = Some((event + 1) % states);
                }
            }
            Behaviour { moves, shown }
        })
}

#[derive(Debug, Clone)]
enum Change {
    Move(usize, usize, Option<usize>),
    Show(usize, usize),
    /// Split a state: one way into it now leads to a copy that differs in
    /// where an event goes.
    Hide(usize, usize, usize, Option<usize>),
}

fn changed(original: &Behaviour, changes: &[Change]) -> Behaviour {
    let mut out = original.clone();
    let events = out.events();
    for change in changes {
        let n = out.moves.len();
        match *change {
            Change::Move(state, event, to) => {
                out.moves[state % n][event % events] = to.map(|t| t % n);
            }
            Change::Show(state, label) => out.shown[state % n] = label,
            Change::Hide(from, via, event, to) => {
                if let Some(target) = out.moves[from % n][via % events] {
                    let mut copy = out.moves[target].clone();
                    copy[event % events] = to.map(|t| t % n);
                    out.moves.push(copy);
                    out.shown.push(out.shown[target]);
                    out.moves[from % n][via % events] = Some(n);
                }
            }
        }
    }
    out
}

fn change() -> impl Strategy<Value = Change> {
    let to = || proptest::option::of(0..8usize);
    prop_oneof![
        (0..8usize, 0..8usize, to()).prop_map(|(s, e, t)| Change::Move(s, e, t)),
        (0..8usize, 0..3usize).prop_map(|(s, l)| Change::Show(s, l)),
        (0..8usize, 0..8usize, 0..8usize, to()).prop_map(|(a, b, c, t)| Change::Hide(a, b, c, t)),
    ]
}

fn model() -> impl Strategy<Value = Behaviour> {
    (2..5usize, 1..4usize).prop_flat_map(|(s, e)| behaviour(s, e, 3))
}

/// The claim a clean run makes, in both directions.
#[test]
fn a_deviation_is_reported_exactly_when_there_is_one() {
    let cases = (
        model(),
        proptest::collection::vec(change(), 0..3),
        0..2usize,
    );
    check_all(cases, |(model, changes, extra)| {
        let server = changed(&model, &changes);
        let same = model.equals(&server);
        let (report, strangers) = block_on(async {
            let (url, shared) = start(server.clone()).await;
            let options = ConformanceOptions {
                extra_states: extra,
                ..quiet(&url)
            };
            let report = conform(&model.yaml(), options).await;
            let strangers = shared.1.lock().unwrap().strangers.clone();
            (report, strangers)
        });
        prop_assert!(strangers.is_empty(), "touched {strangers:?}");
        let text = report.render_text();
        let found = codes(&report);
        if found.contains("V100") {
            prop_assert!(!same, "false alarm: {text}");
        }
        prop_assert!(found.contains("V100") != found.contains("V105"), "{text}");
        if server.size() <= model.size() + extra {
            prop_assert_eq!(found.contains("V105"), same, "{}", text);
        }
        Ok(())
    });
}

/// Races and walks must not cry wolf on a correct server either.
#[test]
fn a_correct_server_passes_everything() {
    check_all(model(), |model| {
        let report = block_on(async {
            let (url, _) = start(model.clone()).await;
            let options = ConformanceOptions {
                race_rounds: 2,
                walks: 10,
                ..quiet(&url)
            };
            conform(&model.yaml(), options).await
        });
        prop_assert!(report.is_ok(), "{}", report.render_text());
        prop_assert!(codes(&report).contains("V105"));
        Ok(())
    });
}

/// What was learned is what the server does, and passes its own check.
#[test]
fn learning_recovers_the_server() {
    let servers = (1..5usize, 1..4usize).prop_flat_map(|(s, e)| behaviour(s, e, 2));
    check_all(servers, |server| {
        let result = block_on(async {
            let (url, _) = start(server.clone()).await;
            let learned = learn(&server.yaml(), quiet(&url)).await?;
            let yaml = format!("name: learned\n{}", learned.yaml);
            Ok::<_, String>((learned, conform(&yaml, quiet(&url)).await))
        });
        // Beyond one hidden state the suite makes no promise.
        let promised = |found: usize| server.size() <= found + 1;
        match result {
            Ok((learned, report)) => {
                prop_assert_eq!(learned.extra_states, Some(1));
                prop_assert!(report.is_ok(), "{}\n{}", learned.yaml, report.render_text());
                if promised(learned.states) {
                    prop_assert_eq!(learned.states, server.size(), "{}", learned.yaml);
                }
            }
            Err(why) => {
                prop_assert!(why.contains("only one state"), "{why}");
                prop_assert!(server.size() == 1 || !promised(1));
            }
        }
        Ok(())
    });
}

const JOB: &str = "
name: jobs
machines:
  job:
    guards:
      did_something: 'body_json.used > 0'
    states:
      - { name: queued, on: { start: running, drop: dropped } }
      - { name: running, on: { finish: { target: done, guard: did_something } } }
      - { name: done }
      - { name: dropped }
invariants:
  - { id: work-before-done, machine: job, precedes: { before: running, target: done } }
conformance:
  job:
    create: { POST: /jobs, json: { size: 3 } }
    observe: { GET: '/jobs/{id}' }
    events:
      start: { POST: '/jobs/{id}/start' }
      drop: { POST: '/jobs/{id}/drop' }
      finish: { POST: '/jobs/{id}/finish', json: { used: 3 }, vary: [{ used: 9 }] }
    delete: { DELETE: '/jobs/{id}' }
    rules:
      - { id: size-is-fixed, that: 'after.size == created.size' }
      - { id: used-within-size, on: [finish], that: 'after.used <= after.size' }
      - { id: finishing-is-final, on: [finish], that: 'after.status == \"done\"' }
";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Flaw {
    None,
    /// Reads the state, thinks, then writes.
    CheckThenAct,
    Overuse,
    SkipsWork,
    Crashes,
    /// Every fifth start is turned away.
    Moody,
    ChokesOnBody,
    IgnoresGuard,
    /// Starting writes its result twice, the second time from memory.
    LostUpdate,
    /// Hands out the same instance every time.
    Singleton,
    /// Reads lag behind writes.
    Lagging,
    NeedsAuth,
}

type Jobs = Arc<Mutex<(u64, BTreeMap<u64, Value>)>>;

fn now_ms() -> u64 {
    let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    u64::try_from(since.unwrap().as_millis()).unwrap()
}

async fn job_server(flaw: Flaw) -> String {
    let jobs = Jobs::default();
    let allowed =
        move |headers: &HeaderMap| flaw != Flaw::NeedsAuth || headers.contains_key("authorization");
    let app = Router::new()
        .route(
            "/jobs",
            post(move |State(jobs): State<Jobs>, headers: HeaderMap, Json(body): Json<Value>| async move {
                if !allowed(&headers) {
                    return (StatusCode::UNAUTHORIZED, Json(json!({})));
                }
                let mut jobs = jobs.lock().unwrap();
                if flaw != Flaw::Singleton || jobs.0 == 0 {
                    jobs.0 += 1;
                }
                let id = jobs.0;
                let job = json!({ "id": id, "status": "queued", "size": body["size"], "used": 0 });
                jobs.1.insert(id, job.clone());
                (StatusCode::CREATED, Json(job))
            }),
        )
        .route(
            "/jobs/{id}",
            get(|State(jobs): State<Jobs>, Path(id): Path<u64>| async move {
                match jobs.lock().unwrap().1.get_mut(&id) {
                    Some(job) if job["visible_at"].as_u64().is_some_and(|t| t <= now_ms()) => {
                        job["status"] = job["next"].clone();
                        (StatusCode::OK, Json(job.clone()))
                    }
                    Some(job) => (StatusCode::OK, Json(job.clone())),
                    None => (StatusCode::NOT_FOUND, Json(json!({}))),
                }
            })
            .delete(|State(jobs): State<Jobs>, Path(id): Path<u64>| async move {
                jobs.lock().unwrap().1.remove(&id);
                StatusCode::NO_CONTENT
            }),
        )
        .route(
            "/jobs/{id}/{event}",
            post(
                move |State(jobs): State<Jobs>,
                      Path((id, event)): Path<(u64, String)>,
                      body: Option<Json<Value>>| async move {
                    if flaw == Flaw::LostUpdate && event == "finish" {
                        tokio::time::sleep(Duration::from_millis(5)).await;
                    }
                    let read = || jobs.lock().unwrap().1.get(&id).cloned();
                    let Some(job) = read() else {
                        return StatusCode::NOT_FOUND;
                    };
                    let current = if flaw == Flaw::Lagging && !job["next"].is_null() {
                        "next"
                    } else {
                        "status"
                    };
                    let status = job[current].as_str().unwrap().to_string();
                    let target = match (status.as_str(), event.as_str()) {
                        ("queued", "start") if flaw == Flaw::Moody && id % 5 == 0 => None,
                        ("queued", "start") => Some("running"),
                        ("queued", "drop") => Some("dropped"),
                        ("running", "finish") => Some("done"),
                        ("queued", "finish") if flaw == Flaw::SkipsWork => Some("done"),
                        ("done", "drop") if flaw == Flaw::Crashes => {
                            return StatusCode::INTERNAL_SERVER_ERROR;
                        }
                        _ => None,
                    };
                    let used = body.and_then(|b| b["used"].as_u64()).unwrap_or(0);
                    let Some(target) = target else {
                        return StatusCode::CONFLICT;
                    };
                    if used > 3 && flaw == Flaw::ChokesOnBody {
                        return StatusCode::INTERNAL_SERVER_ERROR;
                    }
                    if event == "finish" && used == 0 && flaw != Flaw::IgnoresGuard {
                        return StatusCode::UNPROCESSABLE_ENTITY;
                    }
                    if used > 3 && flaw != Flaw::Overuse {
                        return StatusCode::UNPROCESSABLE_ENTITY;
                    }
                    if flaw == Flaw::CheckThenAct {
                        tokio::time::sleep(Duration::from_millis(5)).await;
                    }
                    if flaw == Flaw::LostUpdate && event == "start" {
                        if let Some(job) = jobs.lock().unwrap().1.get_mut(&id) {
                            job["status"] = target.into();
                        }
                        tokio::time::sleep(Duration::from_millis(25)).await;
                        if let Some(job) = jobs.lock().unwrap().1.get_mut(&id) {
                            job["status"] = target.into();
                        }
                        return StatusCode::OK;
                    }
                    let mut jobs = jobs.lock().unwrap();
                    let Some(job) = jobs.1.get_mut(&id) else {
                        return StatusCode::NOT_FOUND;
                    };
                    if flaw != Flaw::CheckThenAct && job[current] != status.as_str() {
                        return StatusCode::CONFLICT;
                    }
                    job["used"] = used.into();
                    if flaw == Flaw::Lagging {
                        job["next"] = target.into();
                        job["visible_at"] = now_ms().saturating_add(40).into();
                    } else {
                        job["status"] = target.into();
                    }
                    StatusCode::OK
                },
            ),
        )
        .with_state(jobs);
    serve(app).await
}

async fn job_report(flaw: Flaw) -> CheckReport {
    conform(JOB, at(&job_server(flaw).await)).await
}

#[tokio::test]
async fn a_correct_server_is_complete_with_races_and_rules() {
    let report = job_report(Flaw::None).await;
    assert!(report.is_ok(), "{}", report.render_text());
    assert_eq!(codes(&report), BTreeSet::from(["V105"]));
    assert_eq!(report.proved_count, 0, "a live run proves nothing");
}

#[tokio::test]
async fn a_check_then_act_race_is_found() {
    let report = job_report(Flaw::CheckThenAct).await;
    let races: Vec<&str> = report
        .findings
        .iter()
        .filter(|f| f.code == "V101")
        .map(|f| f.subject.as_str())
        .collect();
    assert!(races.contains(&"job: start + start"), "{races:?}");
    assert!(races.contains(&"job: drop + start"), "{races:?}");
    // One request at a time the server is right, and that is worth saying.
    assert!(codes(&report).contains("V105"));
}

#[tokio::test]
async fn a_data_rule_is_checked_where_the_server_may_choose() {
    let report = job_report(Flaw::Overuse).await;
    let broken: Vec<&str> = report
        .findings
        .iter()
        .filter(|f| f.code == "V102")
        .map(|f| f.subject.as_str())
        .collect();
    assert_eq!(broken, ["job: used-within-size"]);
    assert!(!report.is_ok());
}

#[tokio::test]
async fn a_shortcut_names_the_invariant_it_breaks() {
    let report = job_report(Flaw::SkipsWork).await;
    let found = report.findings.iter().find(|f| f.code == "V100").unwrap();
    assert_eq!(found.subject, "job: finish");
    assert!(
        found.message.contains("on a fresh instance"),
        "{}",
        found.message
    );
    assert!(
        found.message.contains("`work-before-done`"),
        "{}",
        found.message
    );
    let witness = found.counterexample.as_ref().unwrap();
    assert!(witness.self_verified);
    assert_eq!(witness.steps.len(), 2, "create and finish are enough");
}

#[tokio::test]
async fn a_server_error_is_its_own_finding() {
    let report = job_report(Flaw::Crashes).await;
    let found = report.findings.iter().find(|f| f.code == "V103").unwrap();
    assert!(
        found.message.contains("`start, finish`"),
        "{}",
        found.message
    );
}

#[tokio::test]
async fn a_server_that_changes_its_mind_is_never_called_complete() {
    let report = job_report(Flaw::Moody).await;
    assert!(!codes(&report).contains("V105"), "{}", report.render_text());
    let why = learn(JOB, at(&job_server(Flaw::Moody).await))
        .await
        .unwrap_err();
    assert!(why.contains("not deterministic"), "{why}");
}

#[tokio::test]
async fn a_credential_is_sent_and_never_reported() {
    let url = job_server(Flaw::NeedsAuth).await;
    let without = conform(JOB, at(&url)).await;
    assert!(!without.is_ok(), "nothing was checked, so nothing may pass");

    let options = ConformanceOptions {
        auth: Some("Bearer s3cr3t".to_string()),
        ..at(&url)
    };
    assert!(conform(JOB, options.clone()).await.is_ok());
    let wrong = JOB.replace("drop: dropped", "drop: queued");
    assert_ne!(wrong, JOB);
    let report = conform(&wrong, options).await;
    assert!(!report.is_ok());
    let script = export_repro(&report, ReproFormat::Curl, Some(&url));
    assert!(script.contains("$AUTH"));
    for text in [
        script,
        report.render_text(),
        serde_json::to_string(&report).unwrap(),
        report.to_sarif_json().unwrap(),
    ] {
        assert!(!text.contains("s3cr3t"));
    }
}

#[tokio::test]
async fn an_unreachable_server_fails_the_run() {
    let report = conform(JOB, at("http://127.0.0.1:9")).await;
    assert!(!report.is_ok(), "{}", report.render_text());
}

#[tokio::test]
async fn a_binding_that_could_hit_other_data_is_refused() {
    let url = job_server(Flaw::None).await;
    for (good, bad) in [
        (
            "start: { POST: '/jobs/{id}/start' }",
            "start: { POST: '/jobs/7/start' }",
        ),
        (
            "delete: { DELETE: '/jobs/{id}' }",
            "delete: { DELETE: '/jobs' }",
        ),
        (
            "observe: { GET: '/jobs/{id}' }",
            "observe: { GET: '/jobs' }",
        ),
    ] {
        let yaml = JOB.replace(good, bad);
        assert_ne!(yaml, JOB);
        let report = conform(&yaml, at(&url)).await;
        assert_eq!(codes(&report), BTreeSet::from(["V104"]), "{bad}");
    }
}

#[tokio::test]
async fn events_without_a_request_are_listed() {
    let yaml = JOB.replace("      drop: { POST: '/jobs/{id}/drop' }\n", "");
    let report = conform(&yaml, at(&job_server(Flaw::None).await)).await;
    let gap = report.findings.iter().find(|f| f.code == "U100").unwrap();
    assert!(gap.message.contains("`drop`"), "{}", gap.message);
}

#[tokio::test]
async fn a_limit_that_cuts_the_suite_takes_the_claim_with_it() {
    let options = ConformanceOptions {
        max_tests: 3,
        ..at(&job_server(Flaw::None).await)
    };
    let report = conform(JOB, options).await;
    assert!(!codes(&report).contains("V105"));
    assert!(codes(&report).contains("U100"));
}

/// Sharing an instance between tests, or with somebody else, is not an option.
#[tokio::test]
async fn an_instance_handed_out_twice_is_left_alone() {
    let yaml = JOB.replace("    delete: { DELETE: '/jobs/{id}' }\n", "");
    let report = conform(&yaml, at(&job_server(Flaw::Singleton).await)).await;
    let rules: Vec<&str> = report.findings.iter().map(|f| f.rule.as_str()).collect();
    assert!(
        !report.is_ok() && rules.contains(&"conformance-aborted"),
        "{rules:?}"
    );
    // Two tests on one instance would look like deviations.
    assert!(!codes(&report).contains("V100") && !codes(&report).contains("V105"));
}

#[tokio::test]
async fn a_body_the_server_chokes_on_is_found() {
    let report = job_report(Flaw::ChokesOnBody).await;
    let found = report.findings.iter().find(|f| f.code == "V103").unwrap();
    assert!(found.subject.contains("finish"), "{}", found.subject);
    // Right there, rather than by what goes wrong afterwards.
    assert!(
        found.message.contains("expects accepted or refused"),
        "{}",
        found.message
    );
}

#[tokio::test]
async fn a_guard_the_server_ignores_is_found() {
    let report = job_report(Flaw::IgnoresGuard).await;
    let found = report.findings.iter().find(|f| f.code == "V100").unwrap();
    assert_eq!(found.subject, "job: finish (not did_something)");
}

/// Every answer fits some order; only the state at the end does not.
#[tokio::test]
async fn a_lost_update_is_found() {
    let report = job_report(Flaw::LostUpdate).await;
    let found = report.findings.iter().find(|f| f.code == "V101").unwrap();
    assert_eq!(found.subject, "job: finish + start");
    assert!(
        found.message.contains("ending in state `running`"),
        "{}",
        found.message
    );
}

#[tokio::test]
async fn a_lagging_read_is_waited_for_only_when_told_to() {
    let impatient = conform(JOB, at(&job_server(Flaw::Lagging).await)).await;
    assert!(codes(&impatient).contains("V100") || codes(&impatient).contains("U100"));
    let patient = JOB.replace(
        "  job:\n    create",
        "  job:\n    settle: 500ms\n    create",
    );
    let options = ConformanceOptions {
        race_rounds: 0,
        walks: 5,
        workers: 32,
        ..at(&job_server(Flaw::Lagging).await)
    };
    let report = conform(&patient, options).await;
    assert!(report.is_ok(), "{}", report.render_text());
    assert!(codes(&report).contains("V105"));
}
