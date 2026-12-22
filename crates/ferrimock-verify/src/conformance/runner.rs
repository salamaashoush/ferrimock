//! Drives instances of a machine on a live server, one test word at a time.
//!
//! Every test gets an instance of its own, created for it, and every request
//! after that names that instance. Nothing else on the server is addressed.

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use futures_util::stream::{FuturesUnordered, StreamExt};
use rustc_hash::FxHashSet;
use serde_json::Value as JsonValue;

use super::binding::{Binding, Slots, Template};
use super::model::{Expect, Model, Tracker};
use crate::differential::{HttpObservation, exchange_paced, same_origin_redirects};
use crate::verdict::ConcreteRequest;

/// One step of a test.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(super) enum Act {
    Observe,
    /// Index into [`Binding::events`].
    Event(usize),
    /// The same with one of its other bodies.
    Vary(usize, usize),
    /// Move the server's clock.
    Wait(u64),
}

/// What a step was answered with.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Answer {
    /// Names the server uses for the state. A real answer holds one.
    State(Vec<String>),
    Accepted,
    Refused,
    Waited,
    /// Nothing the model has a word for: a server error, a missing instance.
    Broken(String),
}

impl Answer {
    /// Whether `seen` is what this expectation allows.
    pub(super) fn allows(&self, seen: &Self) -> bool {
        match (self, seen) {
            (Self::State(names), Self::State(seen)) => seen.iter().all(|s| names.contains(s)),
            _ => self == seen,
        }
    }

    pub(super) fn say(&self) -> String {
        match self {
            Self::State(names) => format!("state `{}`", names.join("` or `")),
            Self::Accepted => "accepted".to_string(),
            Self::Refused => "refused".to_string(),
            Self::Waited => "time passed".to_string(),
            Self::Broken(why) => why.clone(),
        }
    }
}

/// One request of a run and what came back.
#[derive(Debug, Clone)]
pub(super) struct Exchange {
    pub(super) request: ConcreteRequest,
    pub(super) template: Template,
    pub(super) status: u16,
    pub(super) json: Option<JsonValue>,
    pub(super) summary: String,
}

#[derive(Debug, Clone, Default)]
pub(super) struct Run {
    /// Identifier of the instance; empty when none could be created.
    pub(super) id: String,
    /// The creation, then one per step.
    pub(super) log: Vec<Exchange>,
    pub(super) answers: Vec<Answer>,
}

impl Run {
    /// The body the instance was created with.
    pub(super) fn created(&self) -> JsonValue {
        self.log
            .first()
            .and_then(|x| serde_json::from_str(x.request.body.as_deref()?).ok())
            .unwrap_or(JsonValue::Null)
    }
}

pub(super) struct Runner<'a> {
    pub(super) binding: &'a Binding,
    client: reqwest::Client,
    base_url: String,
    auth: Option<String>,
    workers: usize,
    /// Identifiers of instances that still exist. One that is handed out again
    /// is not fresh, and may not be ours.
    live: Mutex<FxHashSet<String>>,
    leaked: Mutex<Vec<String>>,
    pub(super) requests: AtomicU64,
    pub(super) instances: AtomicU64,
    failures: AtomicUsize,
}

/// Creations that may fail in a row before the target is given up on.
const MAX_FAILED_CREATIONS: usize = 5;

impl<'a> Runner<'a> {
    pub(super) fn new(
        binding: &'a Binding,
        base_url: &str,
        auth: Option<&str>,
        timeout_ms: u64,
        workers: usize,
    ) -> Option<Self> {
        // A clock is shared by everything on the server.
        let workers = if binding.clock.is_some() {
            1
        } else {
            workers.max(1)
        };
        Some(Self {
            binding,
            client: reqwest::Client::builder()
                .timeout(Duration::from_millis(timeout_ms.max(100)))
                .redirect(same_origin_redirects(|status| {
                    matches!(status.as_u16(), 307 | 308)
                }))
                .pool_max_idle_per_host(workers)
                .tcp_nodelay(true)
                .build()
                .ok()?,
            base_url: base_url.trim_end_matches('/').to_string(),
            auth: auth.map(str::to_string),
            workers,
            live: Mutex::new(FxHashSet::default()),
            leaked: Mutex::new(Vec::new()),
            requests: AtomicU64::new(0),
            instances: AtomicU64::new(0),
            failures: AtomicUsize::new(0),
        })
    }

    /// Advice for a server that answers the same test differently.
    pub(super) const fn sharing_hint(&self) -> &'static str {
        if self.workers > 1 {
            "; if instances share something, such as a per-user limit, try `--workers 1`"
        } else {
            ""
        }
    }

    /// Whether the target failed so consistently that going on is pointless.
    pub(super) fn gave_up(&self) -> bool {
        self.failures.load(Ordering::Relaxed) >= MAX_FAILED_CREATIONS
    }

    pub(super) fn leaked(&self) -> Vec<String> {
        self.leaked
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    async fn send(&self, template: &Template, slots: &Slots) -> (Exchange, HttpObservation) {
        let request = template.fill(slots, self.auth.as_deref());
        self.requests.fetch_add(1, Ordering::Relaxed);
        let obs = exchange_paced(&self.client, &self.base_url, &request).await;
        let exchange = Exchange {
            request,
            template: template.clone(),
            status: obs.status,
            json: obs.json.clone(),
            summary: obs.summary(),
        };
        (exchange, obs)
    }

    /// Start a fresh instance. `Err` holds the failed attempt.
    async fn create(&self) -> Result<(Slots, Run), Run> {
        let mut slots = Slots {
            uuid: uuid::Uuid::new_v4().to_string(),
            ..Slots::default()
        };
        // With `PUT /orders/{id}` the client chooses the identifier.
        slots.id.clone_from(&slots.uuid);
        let (exchange, obs) = self.send(&self.binding.create, &slots).await;
        let mut run = Run {
            log: vec![exchange],
            ..Run::default()
        };
        let problem = if !(200..300).contains(&obs.status) {
            Some(format!("creating an instance answered {}", obs.summary()))
        } else if self.binding.client_chooses_id() {
            None
        } else {
            match self.binding.id_of(&obs) {
                Some(id) => {
                    let mut live = self.live.lock().unwrap_or_else(PoisonError::into_inner);
                    slots.id.clone_from(&id);
                    (!live.insert(id.clone())).then(|| {
                        format!("creating twice gave the same instance `{id}`; it may not be ours to change")
                    })
                }
                None => Some("the response to the creation holds no identifier".to_string()),
            }
        };
        if let Some(problem) = problem {
            self.failures.fetch_add(1, Ordering::Relaxed);
            run.answers.push(Answer::Broken(problem));
            return Err(run);
        }
        self.failures.store(0, Ordering::Relaxed);
        self.instances.fetch_add(1, Ordering::Relaxed);
        run.id.clone_from(&slots.id);
        Ok((slots, run))
    }

    async fn discard(&self, slots: &Slots) {
        let locked = |set: &Mutex<FxHashSet<String>>, keep: bool| {
            let mut live = set.lock().unwrap_or_else(PoisonError::into_inner);
            if keep {
                live.insert(slots.id.clone());
            } else {
                live.remove(&slots.id);
            }
        };
        if let Some(delete) = &self.binding.delete {
            // Given up before asking: the server may hand the identifier to
            // another test before its answer to this one arrives.
            locked(&self.live, false);
            let (exchange, _) = self.send(delete, slots).await;
            if (200..300).contains(&exchange.status) || matches!(exchange.status, 404 | 410) {
                return;
            }
            locked(&self.live, true);
        }
        self.leaked
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(slots.id.clone());
    }

    pub(super) fn template_of(&self, act: Act) -> Option<&Template> {
        match act {
            Act::Observe => Some(&self.binding.observe),
            Act::Event(at) => self.binding.events.get(at).map(|e| &e.request),
            Act::Vary(at, body) => self.binding.events.get(at)?.vary.get(body),
            Act::Wait(_) => self.binding.clock.as_ref(),
        }
    }

    fn classify(&self, act: Act, obs: &HttpObservation) -> Answer {
        let ok = (200..300).contains(&obs.status);
        match act {
            Act::Observe if ok => match self.binding.state_of(obs) {
                Some(name) => Answer::State(vec![name]),
                None => Answer::Broken("the response shows no state".to_string()),
            },
            Act::Event(_) | Act::Vary(..) if ok => Answer::Accepted,
            Act::Event(_) | Act::Vary(..) if self.binding.refuses(obs.status) => Answer::Refused,
            Act::Wait(_) if ok => Answer::Waited,
            _ => Answer::Broken(obs.summary()),
        }
    }

    async fn act(
        &self,
        act: Act,
        slots: &mut Slots,
        expected: Option<&Expect>,
    ) -> (Exchange, Answer) {
        if let Act::Wait(ms) = act {
            slots.ms = ms;
        }
        let Some(template) = self.template_of(act) else {
            let nothing = Exchange {
                request: ConcreteRequest::new("GET", "/"),
                template: self.binding.observe.clone(),
                status: 0,
                json: None,
                summary: "not bound".to_string(),
            };
            return (nothing, Answer::Broken("not bound".to_string()));
        };
        let deadline = tokio::time::Instant::now() + Duration::from_millis(self.binding.settle_ms);
        let mut pause = Duration::from_millis(5);
        loop {
            let (exchange, obs) = self.send(template, slots).await;
            let answer = self.classify(act, &obs);
            // Only reading can be repeated without changing the test.
            let settled = act != Act::Observe
                || expected.is_none_or(|e| e.allows(&answer))
                || tokio::time::Instant::now() >= deadline;
            if settled {
                return (exchange, answer);
            }
            tokio::time::sleep(pause).await;
            pause = (pause * 2).min(Duration::from_millis(200));
        }
    }

    /// Run `word` on a fresh instance. With a model, stop at the first answer
    /// it does not allow.
    pub(super) async fn run(&self, word: &[Act], model: Option<&Model<'_>>) -> Run {
        let (mut slots, mut run) = match self.create().await {
            Ok(started) => started,
            Err(failed) => return failed,
        };
        let mut tracker: Option<Tracker<'_>> = model.map(Model::track);
        for &act in word {
            let expected = tracker.as_ref().map(|t| t.expect(act));
            let (exchange, answer) = self.act(act, &mut slots, expected.as_ref()).await;
            let stop = expected.is_some_and(|e| !e.allows(&answer));
            if let Some(tracker) = &mut tracker {
                tracker.advance(act, &answer);
            }
            run.log.push(exchange);
            run.answers.push(answer);
            if stop {
                break;
            }
        }
        self.discard(&slots).await;
        run
    }

    /// Walk `prefix`, then fire both events at once, then look.
    pub(super) async fn race(&self, prefix: &[Act], pair: [Act; 2]) -> Option<([Answer; 3], Run)> {
        let (mut slots, mut run) = self.create().await.ok()?;
        for &act in prefix {
            let (exchange, answer) = self.act(act, &mut slots, None).await;
            run.log.push(exchange);
            run.answers.push(answer);
        }
        let (mut left, mut right) = (slots.clone(), slots.clone());
        let ((first, a), (second, b)) = tokio::join!(
            self.act(pair[0], &mut left, None),
            self.act(pair[1], &mut right, None)
        );
        if self.binding.settle_ms > 0 {
            tokio::time::sleep(Duration::from_millis(self.binding.settle_ms)).await;
        }
        let (look, state) = self.act(Act::Observe, &mut slots, None).await;
        run.log.extend([first, second, look]);
        run.answers.extend([a.clone(), b.clone(), state.clone()]);
        self.discard(&slots).await;
        Some(([a, b, state], run))
    }

    /// Run `task` for every index below `count`, `workers` at a time, and keep
    /// the results in order.
    pub(super) async fn each<R, F>(
        &self,
        count: usize,
        task: impl Fn(usize) -> F + Send + Sync,
    ) -> Vec<Option<R>>
    where
        R: Send,
        F: Future<Output = R> + Send,
    {
        let mut out: Vec<Option<R>> = Vec::new();
        out.resize_with(count, || None);
        let mut waiting = 0..count;
        let mut active = FuturesUnordered::new();
        let numbered = |at: usize| {
            let work = task(at);
            async move { (at, work.await) }
        };
        for at in waiting.by_ref().take(self.workers) {
            active.push(numbered(at));
        }
        while let Some((at, result)) = active.next().await {
            if let Some(slot) = out.get_mut(at) {
                *slot = Some(result);
            }
            if !self.gave_up()
                && let Some(next) = waiting.next()
            {
                active.push(numbered(next));
            }
        }
        out
    }
}
