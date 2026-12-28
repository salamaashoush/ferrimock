//! How a machine's events and states appear on a real API.
//!
//! What `conformance:` leaves out is inferred: events from the mocks that fire
//! them or from an operation named after them, the rest from the collection the
//! instance lives in.

use std::collections::BTreeMap;

use ferrimock::config::{BoundRequest, ConformanceConfig, DataRule};
use ferrimock::types::{UrlPattern, json_path_lookup};
use serde_json::{Map as JsonMap, Value as JsonValue};

use crate::differential::{BodyPlan, DiscoveredOp, HttpObservation, group_crud_resources};
use crate::tefsm::CompiledMachine;
use crate::tefsm::guard::{opens, request_with};
use crate::tefsm::model::KeyExpr;
use crate::trace_rv::parse_duration_ms;
use crate::verdict::ConcreteRequest;

const WITNESS_STATES: usize = 4_096;
/// Stands in for the instance while a guard is evaluated offline.
const SAMPLE_ID: &str = "1";

/// Values only known while a test runs.
#[derive(Debug, Clone, Default)]
pub(super) struct Slots {
    pub(super) id: String,
    pub(super) uuid: String,
    pub(super) ms: u64,
}

impl Slots {
    fn fill(&self, text: &str) -> String {
        text.replace("{id}", &self.id)
            .replace("{uuid}", &self.uuid)
            .replace("{ms}", &self.ms.to_string())
    }

    fn fill_json(&self, value: &JsonValue) -> JsonValue {
        match value {
            JsonValue::String(text) if text == "{ms}" => self.ms.into(),
            JsonValue::String(text) => self.fill(text).into(),
            JsonValue::Array(items) => items.iter().map(|v| self.fill_json(v)).collect(),
            JsonValue::Object(fields) => fields
                .iter()
                .map(|(k, v)| (k.clone(), self.fill_json(v)))
                .collect::<JsonMap<_, _>>()
                .into(),
            other => other.clone(),
        }
    }
}

/// A request with `{id}`, `{uuid}` and `{ms}` still open.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Template {
    pub(super) method: String,
    pub(super) path: String,
    pub(super) headers: Vec<(String, String)>,
    pub(super) json: Option<JsonValue>,
}

impl Template {
    fn new(method: &str, path: impl Into<String>) -> Self {
        Self {
            method: method.to_string(),
            path: path.into(),
            headers: Vec::new(),
            json: None,
        }
    }

    fn from_config(what: &str, config: &BoundRequest) -> Result<Self, String> {
        let (method, path) = config.target().ok_or_else(|| {
            format!("`{what}` has to name one method and path, as in `POST: /orders`")
        })?;
        if !path.starts_with('/') {
            return Err(format!("`{what}` path `{path}` has to start with `/`"));
        }
        Ok(Self {
            json: config.json.clone(),
            headers: config.headers.clone().into_iter().collect(),
            ..Self::new(method, path)
        })
    }

    /// Whether it says which instance it is about.
    fn names_instance(&self) -> bool {
        self.path.contains("{id}")
            || self.headers.iter().any(|(_, v)| v.contains("{id}"))
            || self
                .json
                .as_ref()
                .is_some_and(|j| j.to_string().contains("{id}"))
    }

    pub(super) fn fill(&self, slots: &Slots, auth: Option<&str>) -> ConcreteRequest {
        let encoded = Slots {
            id: urlencoding::encode(&slots.id).into_owned(),
            ..slots.clone()
        };
        let mut req = ConcreteRequest::new(self.method.as_str(), encoded.fill(&self.path));
        req.headers = self
            .headers
            .iter()
            .map(|(name, value)| (name.clone(), slots.fill(value)))
            .collect();
        let has = |req: &ConcreteRequest, name: &str| {
            req.headers
                .iter()
                .any(|(k, _)| k.eq_ignore_ascii_case(name))
        };
        if let Some(auth) = auth
            && !has(&req, "authorization")
        {
            req.headers
                .push(("authorization".to_string(), auth.to_string()));
        }
        if let Some(json) = &self.json {
            req.body = Some(slots.fill_json(json).to_string());
            if !has(&req, "content-type") {
                req.headers
                    .push(("content-type".to_string(), "application/json".to_string()));
            }
        }
        req
    }

    /// Take over what `req`, a filled copy of this template, changed.
    fn altered(&self, req: &ConcreteRequest) -> Self {
        Self {
            json: req
                .body
                .as_deref()
                .and_then(|body| serde_json::from_str(body).ok()),
            headers: req
                .headers
                .iter()
                .filter(|(name, _)| !name.eq_ignore_ascii_case("content-type"))
                .cloned()
                .collect(),
            path: match req.url.split_once('?') {
                Some((_, query)) if !self.path.contains('?') => format!("{}?{query}", self.path),
                _ => self.path.clone(),
            },
            ..self.clone()
        }
    }

    pub(super) fn with_body(&self, patch: &JsonValue) -> Self {
        let mut out = self.clone();
        match (&mut out.json, patch) {
            (Some(JsonValue::Object(base)), JsonValue::Object(patch)) => {
                base.extend(patch.clone());
            }
            (slot, patch) => *slot = Some(patch.clone()),
        }
        out
    }
}

/// One way to fire an event.
#[derive(Debug, Clone)]
pub(super) struct EventBinding {
    pub(super) event: String,
    pub(super) request: Template,
    /// What the engine says about each guard on this event for this request.
    pub(super) guards: BTreeMap<String, bool>,
    /// Bodies the server may refuse for reasons the machine does not know.
    pub(super) vary: Vec<Template>,
}

impl EventBinding {
    pub(super) fn label(&self) -> String {
        let shut: Vec<&str> = self
            .guards
            .iter()
            .filter(|(_, open)| !**open)
            .map(|(name, _)| name.as_str())
            .collect();
        if shut.is_empty() {
            self.event.clone()
        } else {
            format!("{} (not {})", self.event, shut.join(", "))
        }
    }
}

#[derive(Debug, Clone)]
pub(super) struct Binding {
    pub(super) name: String,
    pub(super) create: Template,
    pub(super) id_at: Option<String>,
    pub(super) observe: Template,
    pub(super) state_at: Option<String>,
    /// Server names of each machine state, where they differ.
    aliases: BTreeMap<String, Vec<String>>,
    pub(super) events: Vec<EventBinding>,
    pub(super) delete: Option<Template>,
    pub(super) refusal: Vec<u16>,
    pub(super) settle_ms: u64,
    pub(super) clock: Option<Template>,
    pub(super) rules: Vec<DataRule>,
    /// Events of the machine no request was found for.
    pub(super) unbound: Vec<String>,
}

impl Binding {
    /// Bind `machine`, or say what is wrong with `config`.
    pub(super) fn of_machine(
        machine: &CompiledMachine,
        config: Option<&ConformanceConfig>,
        operations: &[DiscoveredOp],
    ) -> Result<Self, String> {
        let events: Vec<String> = {
            let mut names: Vec<String> = machine
                .states
                .iter()
                .flat_map(|s| s.edges.iter().map(|e| e.event.clone()))
                .collect();
            names.sort();
            names.dedup();
            names
        };
        let default = ConformanceConfig::default();
        let config = config.unwrap_or(&default);
        for name in config.events.keys() {
            if !events.contains(name) {
                return Err(format!("machine `{}` has no event `{name}`", machine.name));
            }
        }
        for rule in &config.rules {
            if let Some(name) = rule.on.iter().find(|name| !events.contains(name)) {
                return Err(format!(
                    "rule `{}` names the unknown event `{name}`",
                    rule.id
                ));
            }
        }
        for state in config.observe.iter().flat_map(|o| o.states.keys()) {
            if !machine.state_index.contains_key(state) {
                return Err(format!("machine `{}` has no state `{state}`", machine.name));
            }
        }

        let mut found: BTreeMap<String, Template> = BTreeMap::new();
        for name in &events {
            let explicit = config.events.get(name);
            let request = match explicit {
                Some(bound) => Some(Template::from_config(&format!("events.{name}"), bound)?),
                None => from_mock(machine, name)?,
            };
            if let Some(request) = request {
                found.insert(name.clone(), request);
            }
        }
        let mut out = Self::around(&machine.name, config, &found, operations)?;
        for name in &events {
            let guards = guards_on(machine, name);
            let Some(request) = found
                .get(name)
                .cloned()
                .or_else(|| out.operation_for(name, operations))
            else {
                out.unbound.push(name.clone());
                continue;
            };
            let vary = config
                .events
                .get(name)
                .map_or(&[][..], |b| b.vary.as_slice());
            out.bind_event(name, &request, vary, &guards)?;
        }
        Ok(out)
    }

    /// Bind an API whose machine is not known yet.
    pub(super) fn of_unknown(
        name: &str,
        config: Option<&ConformanceConfig>,
        operations: &[DiscoveredOp],
    ) -> Result<Self, String> {
        let default = ConformanceConfig::default();
        let config = config.unwrap_or(&default);
        let mut found = BTreeMap::new();
        for (event, bound) in &config.events {
            let what = format!("events.{event}");
            found.insert(event.clone(), Template::from_config(&what, bound)?);
        }
        let mut out = Self::around(name, config, &found, operations)?;
        if found.is_empty() {
            found = out.actions(operations);
        }
        if found.is_empty() {
            return Err(format!(
                "no events are known for `{name}`: list them under `conformance.{name}.events`, or attach an OpenAPI document that declares operations such as `POST {}/pay`",
                out.observe.path
            ));
        }
        for (event, request) in &found {
            out.bind_event(event, request, &[], &BTreeMap::new())?;
        }
        Ok(out)
    }

    /// Everything but the events.
    fn around(
        name: &str,
        config: &ConformanceConfig,
        events: &BTreeMap<String, Template>,
        operations: &[DiscoveredOp],
    ) -> Result<Self, String> {
        let item = config
            .observe
            .as_ref()
            .and_then(BoundRequest::target)
            .filter(|(method, _)| *method == "GET")
            .map(|(_, path)| path.to_string())
            .or_else(|| {
                // `/orders/{id}/pay` is about `/orders/{id}`.
                events.values().find_map(|t| {
                    let end = t.path.find("{id}")? + "{id}".len();
                    t.path.get(..end).map(str::to_string)
                })
            });
        let group = group_crud_resources(operations)
            .into_iter()
            .find(|g| match &item {
                Some(item) => same_shape(&format!("{}/{{id}}", g.collection_path), item),
                None => names_collection(&g.collection_path, name),
            });
        let item = item.or_else(|| {
            group
                .as_ref()
                .map(|g| format!("{}/{{id}}", g.collection_path))
        });

        let missing = |part: &str| {
            format!(
                "cannot tell how to {part} `{name}`: write `conformance.{name}.{part}`, or attach the OpenAPI document that declares it"
            )
        };
        let create = if let Some(bound) = &config.create {
            Template::from_config("create", bound)?
        } else {
            let collection = item
                .as_deref()
                .and_then(|i| i.strip_suffix("/{id}"))
                .ok_or_else(|| missing("create"))?;
            Template::new("POST", collection)
        };
        let create = Template {
            json: create.json.clone().or_else(|| {
                let op = group.as_ref()?.create_op.as_ref()?;
                example_body(op)
            }),
            ..create
        };
        let observe = match &config.observe {
            Some(bound) => Template::from_config("observe", bound)?,
            None => Template::new("GET", item.ok_or_else(|| missing("observe"))?),
        };
        if observe.method != "GET" || !observe.names_instance() {
            return Err("`observe` has to be a GET that contains `{id}`".to_string());
        }
        let delete = match &config.delete {
            Some(bound) => Some(Template::from_config("delete", bound)?),
            None => group
                .as_ref()
                .and_then(|g| g.delete_op.as_ref())
                .map(|_| Template::new("DELETE", observe.path.clone())),
        };
        if delete.as_ref().is_some_and(|d| !d.names_instance()) {
            return Err(
                "`delete` has to contain `{id}`: it would remove more than the instance under test"
                    .to_string(),
            );
        }
        let settle_ms = match &config.settle {
            Some(raw) => parse_duration_ms(raw)
                .ok_or_else(|| format!("`settle: {raw}` is not a duration"))?,
            None => 0,
        };
        let observed = config.observe.as_ref();
        Ok(Self {
            name: name.to_string(),
            create,
            id_at: config.create.as_ref().and_then(|c| c.id.clone()),
            observe,
            state_at: observed.and_then(|o| o.state.clone()),
            aliases: observed.map_or_default(|o| {
                o.states
                    .iter()
                    .map(|(state, names)| (state.clone(), names.as_slice().to_vec()))
                    .collect()
            }),
            events: Vec::new(),
            delete,
            refusal: config.refusal.clone(),
            settle_ms,
            clock: config
                .clock
                .as_ref()
                .map(|c| Template::from_config("clock", c))
                .transpose()?,
            rules: config.rules.clone(),
            unbound: Vec::new(),
        })
    }

    fn bind_event(
        &mut self,
        event: &str,
        request: &Template,
        vary: &[JsonValue],
        guards: &BTreeMap<String, String>,
    ) -> Result<(), String> {
        if !request.names_instance() {
            return Err(format!(
                "the request for event `{event}` ({} {}) does not contain `{{id}}`: it could change something this run did not create",
                request.method, request.path
            ));
        }
        let vary: Vec<Template> = vary.iter().map(|patch| request.with_body(patch)).collect();
        let sample = Slots {
            id: SAMPLE_ID.to_string(),
            ..Slots::default()
        };
        let verdicts = |template: &Template| -> BTreeMap<String, bool> {
            let req = template.fill(&sample, None);
            guards
                .iter()
                .map(|(name, source)| (name.clone(), opens(source, SAMPLE_ID, &req)))
                .collect()
        };
        let mut push = |template: Template, vary: Vec<Template>| {
            let guards = verdicts(&template);
            if !self
                .events
                .iter()
                .any(|e| e.event == event && e.guards == guards)
            {
                self.events.push(EventBinding {
                    event: event.to_string(),
                    request: template,
                    guards,
                    vary,
                });
            }
        };
        if guards.is_empty() {
            push(request.clone(), vary);
            return Ok(());
        }
        // One request on each side of every guard.
        let base = request.fill(&sample, None);
        let mut vary = Some(vary);
        for source in guards.values() {
            for wanted in [true, false] {
                if let Some(req) = request_with(source, SAMPLE_ID, &base, wanted) {
                    let vary = if wanted { vary.take() } else { None };
                    push(request.altered(&req), vary.unwrap_or_default());
                }
            }
        }
        Ok(())
    }

    /// `POST /orders/{id}/pay` for the event `pay`.
    fn operation_for(&self, event: &str, operations: &[DiscoveredOp]) -> Option<Template> {
        self.actions(operations).remove(&event_name(event))
    }

    /// Operations below the instance, by the event they are named after.
    fn actions(&self, operations: &[DiscoveredOp]) -> BTreeMap<String, Template> {
        operations
            .iter()
            .filter(|op| matches!(op.method.as_str(), "POST" | "PUT" | "PATCH"))
            .filter_map(|op| {
                let (item, action) = op.path().rsplit_once('/')?;
                if action.contains('{') || !same_shape(item, &self.observe.path) {
                    return None;
                }
                let path = format!("{}/{action}", self.observe.path);
                let template = Template {
                    json: example_body(op),
                    ..Template::new(op.method.as_str(), path)
                };
                Some((event_name(action), template))
            })
            .collect()
    }

    /// Whether the creation carries the identifier instead of returning it.
    pub(super) fn client_chooses_id(&self) -> bool {
        self.create.names_instance()
    }

    pub(super) fn id_of(&self, obs: &HttpObservation) -> Option<String> {
        let text = |value: &JsonValue| match value {
            JsonValue::String(s) if !s.is_empty() => Some(s.clone()),
            JsonValue::Number(n) => Some(n.to_string()),
            _ => None,
        };
        if let Some(path) = &self.id_at {
            return json_path_lookup(obs.json.as_ref()?, path).and_then(text);
        }
        let own = format!("{}_id", self.name.to_ascii_lowercase());
        obs.record()
            .and_then(|record| {
                ["id", "uuid", own.as_str(), "key"]
                    .into_iter()
                    .find_map(|name| record.get(name).and_then(text))
            })
            .or_else(|| {
                let location = obs.header("location")?;
                let path = location.split(['?', '#']).next()?;
                path.rsplit('/').find(|s| !s.is_empty()).map(str::to_string)
            })
    }

    /// What the server calls the instance's state.
    pub(super) fn state_of(&self, obs: &HttpObservation) -> Option<String> {
        let text = |value: &JsonValue| match value {
            JsonValue::String(s) => Some(s.clone()),
            JsonValue::Bool(_) | JsonValue::Number(_) => Some(value.to_string()),
            _ => None,
        };
        if let Some(path) = &self.state_at {
            return json_path_lookup(obs.json.as_ref()?, path).and_then(text);
        }
        let record = obs.record()?;
        let own = format!("{}_status", self.name.to_ascii_lowercase());
        ["status", "state", own.as_str(), "phase", "stage"]
            .into_iter()
            .find_map(|name| record.get(name).and_then(text))
    }

    /// Every name the server may use for `state`.
    pub(super) fn server_names(&self, state: &str) -> Vec<String> {
        self.aliases
            .get(state)
            .cloned()
            .unwrap_or_else(|| vec![state.to_string()])
    }

    pub(super) fn refuses(&self, status: u16) -> bool {
        if self.refusal.is_empty() {
            (400..500).contains(&status)
        } else {
            self.refusal.contains(&status)
        }
    }

    /// Where a reader finds the identifier, as a `jq` filter.
    pub(super) fn id_filter(&self) -> String {
        match &self.id_at {
            Some(path) => {
                let path = path.strip_prefix('$').unwrap_or(path);
                if path.starts_with('.') {
                    path.to_string()
                } else {
                    format!(".{path}")
                }
            }
            None => ".id // .data.id // .uuid".to_string(),
        }
    }
}

fn event_name(raw: &str) -> String {
    raw.replace('-', "_").to_ascii_lowercase()
}

/// Whether two path templates differ only in parameter names.
fn same_shape(a: &str, b: &str) -> bool {
    let (a, b): (Vec<&str>, Vec<&str>) = (a.split('/').collect(), b.split('/').collect());
    a.len() == b.len()
        && a.iter()
            .zip(&b)
            .all(|(x, y)| x == y || (x.starts_with('{') && y.starts_with('{')))
}

/// Whether `/v1/orders` is where an `order` lives.
fn names_collection(path: &str, name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    let last = path.rsplit('/').next().unwrap_or("").to_ascii_lowercase();
    let stem = name.strip_suffix('y').unwrap_or(&name);
    [
        name.clone(),
        format!("{name}s"),
        format!("{name}es"),
        format!("{stem}ies"),
    ]
    .contains(&last)
}

fn example_body(op: &DiscoveredOp) -> Option<JsonValue> {
    let plan = BodyPlan::for_op(op, WITNESS_STATES).ok().flatten()?;
    Some(plan.example().clone())
}

/// Sources of the guards on `event`, by name.
fn guards_on(machine: &CompiledMachine, event: &str) -> BTreeMap<String, String> {
    machine
        .states
        .iter()
        .flat_map(|s| &s.edges)
        .filter(|e| e.event == event)
        .filter_map(|e| {
            let name = e.guard.as_ref()?;
            let source = machine.guards.get(name)?.source.clone()?;
            Some((name.clone(), source))
        })
        .collect()
}

/// The request a mock that fires an event answers, with its key as `{id}`.
fn from_mock(machine: &CompiledMachine, event: &str) -> Result<Option<Template>, String> {
    for fire in machine.fire_routes.iter().filter(|f| f.event == event) {
        let (Some(mock), Some(base)) = (&fire.route.mock, &fire.route.base) else {
            continue;
        };
        let KeyExpr::Field(field) = &fire.route.key else {
            continue;
        };
        let [root, capture] = field.0.as_slice() else {
            continue;
        };
        let Some(UrlPattern::Regex(regex)) = mock.request.url_patterns.first() else {
            continue;
        };
        if root != "captures" {
            continue;
        }
        let Some(path) = path_template(regex.as_str(), capture) else {
            return Err(format!(
                "event `{event}`: the URL of mock `{}` cannot be turned into a request; write `events.{event}`",
                mock.id
            ));
        };
        return Ok(Some(Template {
            json: base
                .body
                .as_deref()
                .and_then(|body| serde_json::from_str(body).ok()),
            headers: base
                .headers
                .iter()
                .filter(|(name, _)| !name.eq_ignore_ascii_case("content-type"))
                .cloned()
                .collect(),
            ..Template::new(&base.method, path)
        }));
    }
    Ok(None)
}

/// `^/orders/(?P<id>[^/]+)/pay$` with `capture` as the instance.
fn path_template(regex: &str, capture: &str) -> Option<String> {
    let body = regex.strip_prefix('^')?.strip_suffix('$')?;
    let group = format!("(?P<{capture}>[^/]+)");
    let marked = body.replace(&group, "\u{0}");
    let mut out = String::with_capacity(marked.len());
    let mut chars = marked.chars();
    while let Some(c) = chars.next() {
        match c {
            '\u{0}' => out.push_str("{id}"),
            '\\' => {
                let escaped = chars.next()?;
                if escaped.is_ascii_alphanumeric() {
                    return None;
                }
                out.push(escaped);
            }
            '(' | ')' | '[' | ']' | '*' | '+' | '?' | '.' | '|' | '^' | '$' | '{' | '}' => {
                return None;
            }
            _ => out.push(c),
        }
    }
    out.contains("{id}").then_some(out)
}
