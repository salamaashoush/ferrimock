//! Template access to the machines a collection declared.
//!
//! Reading a machine and moving it are different things and are spelled
//! differently, because a `GET` that advances a lifecycle is the bug every
//! poll-counter scenario has: `machine_state` never moves anything, and
//! `machine_fire` is the only thing that does.

use std::sync::{Arc, OnceLock};

use rustc_hash::FxHashMap;
use tera::{Kwargs, State, TeraResult, Value as TeraValue};

use crate::core::machine::{Fired, Machines};
use crate::types::RequestContext;

/// The machines every template shares.
///
/// One per process, and declarations are merged into it rather than replacing
/// it. Replacing would drop every instance on a hot reload — putting every
/// order back at `created` because a file was touched — and would let the last
/// collection in a directory be the only one whose machines existed.
static MACHINES: OnceLock<Arc<Machines>> = OnceLock::new();

#[must_use]
pub fn get_global_machines() -> Arc<Machines> {
    Arc::clone(MACHINES.get_or_init(|| Arc::new(Machines::new([]))))
}

/// Active [`Machines`] handle for the current render or script call:
/// registry-scoped when inside [`super::ScopedTemplateRuntime`], else the
/// process-global instance.
#[must_use]
pub fn active_machines() -> Arc<Machines> {
    super::renderer::current_machines()
}

fn string_map_from_state(state: &State<'_>, name: &str) -> FxHashMap<String, String> {
    let Ok(Some(val)) = state.get::<TeraValue>(name) else {
        return FxHashMap::default();
    };
    let Some(map) = val.as_map() else {
        return FxHashMap::default();
    };
    map.iter()
        .filter_map(|(k, v)| v.as_str().map(|s| (k.to_string(), s.to_string())))
        .collect()
}

/// Reconstruct a [`RequestContext`] from the live Tera template evaluation
/// state so declarative and callback machine guards see the real HTTP request.
fn request_context_from_state(state: &State<'_>) -> RequestContext {
    let mut ctx = RequestContext::new();
    if let Ok(Some(method)) = state.get::<String>("method") {
        ctx.method = method;
    }
    if let Ok(Some(uri)) = state.get::<String>("uri") {
        ctx.uri = uri;
    }
    if let Ok(Some(path)) = state.get::<String>("path") {
        ctx.path = path;
    }
    // A template sees them decoded, and a context holds them as they were sent.
    let encoded = |values: FxHashMap<String, String>| {
        let encode = |text: &str| urlencoding::encode(text).into_owned();
        values
            .iter()
            .map(|(name, value)| (encode(name), encode(value)))
            .collect()
    };
    ctx.captures = encoded(string_map_from_state(state, "captures"));
    ctx.query = encoded(string_map_from_state(state, "query"));
    ctx.headers = string_map_from_state(state, "headers");
    if let Ok(Some(body)) = state.get::<String>("body") {
        ctx.body = Some(body);
    }
    if let Ok(Some(body_json)) = state.get::<TeraValue>("body_json") {
        ctx.body_json = Some(super::convert::to_json(&body_json));
    }
    if let Ok(Some(vars)) = state.get::<TeraValue>("vars")
        && let serde_json::Value::Object(map) = super::convert::to_json(&vars)
    {
        ctx.vars = Some(map);
    }
    ctx
}

fn instance(kwargs: &Kwargs) -> TeraResult<(String, String)> {
    let machine = kwargs.must_get::<&str>("machine")?.to_string();
    // Keyless is a machine with one instance, which is what a rate limiter or
    // a circuit breaker is: state about the service, not about a resource.
    let key = kwargs
        .get::<&str>("key")?
        .map_or_else(String::new, str::to_string);
    Ok((machine, key))
}

fn unknown(machine: &str) -> tera::Error {
    let known = active_machines()
        .names()
        .iter()
        .map(std::string::ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    tera::Error::message(if known.is_empty() {
        format!("no machine `{machine}` — nothing declares a `machines:` block")
    } else {
        format!("no machine `{machine}` — this collection declares: {known}")
    })
}

pub fn register_all_functions(tera: &mut tera::Tera) {
    // machine_state(machine, key=None) — where an instance is, without moving it
    tera.register_function(
        "machine_state",
        |kwargs: Kwargs, _: &State<'_>| -> TeraResult<String> {
            let (machine, key) = instance(&kwargs)?;
            active_machines()
                .state_of(&machine, &key)
                .map(|state| state.to_string())
                .ok_or_else(|| unknown(&machine))
        },
    );

    // machine_can(machine, event, key=None) — whether the edge exists and its guard holds
    tera.register_function(
        "machine_can",
        |kwargs: Kwargs, state: &State<'_>| -> TeraResult<bool> {
            let (machine, key) = instance(&kwargs)?;
            let event = kwargs.must_get::<&str>("event")?;
            let machines = active_machines();
            if machines.get(&machine).is_none() {
                return Err(unknown(&machine));
            }
            let req_ctx = request_context_from_state(state);
            Ok(machines.can_fire(&machine, &key, event, Some(&req_ctx)))
        },
    );

    // machine_fire(machine, event, key=None) — move, and answer where it landed
    tera.register_function(
        "machine_fire",
        |kwargs: Kwargs, state: &State<'_>| -> TeraResult<String> {
            let (machine, key) = instance(&kwargs)?;
            let event = kwargs.must_get::<&str>("event")?;
            let req_ctx = request_context_from_state(state);
            match active_machines().fire_with_context(&machine, &key, event, Some(&req_ctx)) {
                Fired::Moved { to, .. } => Ok(to.to_string()),
                // A refused move is the mock's answer, not a render failure: a
                // template branching on it is how a 409 gets written.
                Fired::NoEdge { from } => Err(tera::Error::message(format!(
                    "`{machine}` has no `{event}` out of `{from}`"
                ))),
                Fired::Refused { from, guard } => Err(tera::Error::message(format!(
                    "`{machine}` refused `{event}` out of `{from}`: guard `{guard}`"
                ))),
                Fired::NoSuchMachine => Err(unknown(&machine)),
            }
        },
    );

    // machine_try_fire(machine, event, key=None) — non-throwing transition result object
    //
    // NEVER returns Err on NoEdge/Refused so templates and mocks that fire an event can
    // branch cleanly into 409 Conflict responses instead of HTTP 500 render errors.
    tera.register_function(
        "machine_try_fire",
        |kwargs: Kwargs, state: &State<'_>| -> TeraResult<TeraValue> {
            let (machine, key) = instance(&kwargs)?;
            let event = kwargs.must_get::<&str>("event")?;
            let machines = active_machines();
            let req_ctx = request_context_from_state(state);
            let outcome = match machines.fire_with_context(&machine, &key, event, Some(&req_ctx)) {
                Fired::Moved { from, to } => serde_json::json!({
                    "ok": true,
                    "status": "moved",
                    "from": from.as_str(),
                    "to": to.as_str(),
                }),
                Fired::NoEdge { from } => serde_json::json!({
                    "ok": false,
                    "status": "no_edge",
                    "from": from.as_str(),
                    "allowed": machines.allowed_events(&machine, &key),
                }),
                Fired::Refused { from, guard } => serde_json::json!({
                    "ok": false,
                    "status": "refused",
                    "from": from.as_str(),
                    "guard": guard.as_str(),
                }),
                Fired::NoSuchMachine => return Err(unknown(&machine)),
            };
            Ok(super::convert::to_tera(outcome))
        },
    );

    // machine_reset() — put every instance back, for a test that shares a process
    tera.register_function(
        "machine_reset",
        |_: Kwargs, _: &State<'_>| -> TeraResult<String> {
            active_machines().reset();
            Ok(String::new())
        },
    );
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;
    use crate::core::machine::{Edge, Machine, State as MachineState};
    use lean_string::LeanString;

    /// Machines of the test's own, as long as the guard lives.
    #[must_use]
    fn install() -> crate::template::ScopedTemplateRuntime {
        let registry = crate::engine::MockRegistry::isolated();
        let own = crate::template::ScopedTemplateRuntime::enter(registry.template_runtime());
        let state = |name: &str, on: &[(&str, &str)]| MachineState {
            name: LeanString::from(name),
            weight: 1.0,
            empty: Vec::new(),
            on: on
                .iter()
                .map(|(event, target)| Edge {
                    event: LeanString::from(*event),
                    target: LeanString::from(*target),
                    guard: None,
                })
                .collect(),
            after: Vec::new(),
        };
        let machines = active_machines();
        machines.declare(
            "order",
            Machine::new(vec![
                state("created", &[("pay", "paid")]),
                state("paid", &[("ship", "shipped")]),
                state("shipped", &[]),
            ]),
        );
        own
    }

    fn render(body: &str) -> String {
        let mut tera = tera::Tera::default();
        super::register_all_functions(&mut tera);
        tera.add_raw_template("t", body).expect("template");
        tera.render("t", &tera::Context::new()).expect("render")
    }

    /// Reading is not moving. Every poll-counter scenario gets this wrong, and
    /// a `GET` that advances a lifecycle is a mock lying about a safe method.
    #[test]
    fn reading_a_machine_does_not_move_it_and_firing_does() {
        let _own = install();

        assert_eq!(
            render(r#"{{ machine_state(machine="order", key="7") }}"#),
            "created"
        );
        assert_eq!(
            render(r#"{{ machine_state(machine="order", key="7") }}"#),
            "created",
            "reading twice is still where it started"
        );

        assert_eq!(
            render(r#"{{ machine_fire(machine="order", key="7", event="pay") }}"#),
            "paid"
        );
        assert_eq!(
            render(r#"{{ machine_state(machine="order", key="7") }}"#),
            "paid"
        );
        // And a different key is a different instance.
        assert_eq!(
            render(r#"{{ machine_state(machine="order", key="8") }}"#),
            "created"
        );
    }

    #[test]
    fn an_edge_that_does_not_exist_says_so_and_names_what_does() {
        let _own = install();

        let mut tera = tera::Tera::default();
        super::register_all_functions(&mut tera);
        tera.add_raw_template(
            "t",
            r#"{{ machine_fire(machine="order", key="1", event="deliver") }}"#,
        )
        .expect("template");
        let failed = tera
            .render("t", &tera::Context::new())
            .expect_err("no `deliver` out of `created`");
        assert!(
            format!("{failed:?}").contains("deliver"),
            "the error names the event: {failed:?}"
        );

        assert_eq!(
            render(r#"{{ machine_can(machine="order", key="1", event="pay") }}"#),
            "true"
        );
        assert_eq!(
            render(r#"{{ machine_can(machine="order", key="1", event="deliver") }}"#),
            "false"
        );
    }

    /// A machine nobody declared is a typo, and the error is worth more if it
    /// says what was declared instead.
    #[test]
    fn an_undeclared_machine_names_the_ones_that_exist() {
        let _own = install();
        let mut tera = tera::Tera::default();
        super::register_all_functions(&mut tera);
        tera.add_raw_template("t", r#"{{ machine_state(machine="nosuch") }}"#)
            .expect("template");
        let failed = tera
            .render("t", &tera::Context::new())
            .expect_err("`nosuch` is not declared");
        let shown = format!("{failed:?}");
        assert!(shown.contains("nosuch"), "{shown}");
        assert!(shown.contains("order"), "it names what does exist: {shown}");
    }
}
