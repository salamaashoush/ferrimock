//! `machine.*`: the state machines, which mock files, templates and handlers
//! share. `machine` of the `ferrimock` package is the way in.

use std::sync::Arc;

use napi::bindgen_prelude::*;
use napi_derive::napi;

use ferrimock::core::machine::Machines;

/// Says whether a guard that is a function holds, or nothing where it is none.
type Guard<'env> = Function<'env, String, Option<bool>>;

fn failure(e: impl std::fmt::Display) -> Error {
    Error::from_reason(e.to_string())
}

fn machines() -> Arc<Machines> {
    ferrimock::template::get_global_machines()
}

fn holds(machines: &Machines, name: &str, key: &str, guard: &str, asked: &Guard<'_>) -> bool {
    match asked.call(guard.to_string()) {
        Ok(Some(said)) => said,
        Ok(None) => machines.evaluate_guard(name, guard, key, None),
        // A guard that throws lets nothing through.
        Err(_) => false,
    }
}

/// Declare a machine, as an entry of `machines:` in a file does.
#[napi(namespace = "machine")]
pub fn define(name: String, states: serde_json::Value) -> Result<()> {
    let machine = ferrimock::config::machine_from_code(states).map_err(failure)?;
    machines().declare_in_code(name, machine);
    Ok(())
}

/// The state that an instance is in. `undefined` where there is no such machine.
#[napi(namespace = "machine")]
pub fn state(name: String, key: String) -> Either<String, Undefined> {
    let state = machines().state_of(&name, &key);
    state.map_or(Either::B(()), |state| Either::A(state.to_string()))
}

#[napi(namespace = "machine")]
pub fn can(name: String, event: String, key: String, guard: Guard<'_>) -> bool {
    let machines = machines();
    machines.can(&name, &key, &event, |asked| {
        holds(&machines, &name, &key, asked, &guard)
    })
}

#[napi(namespace = "machine")]
pub fn fire(
    name: String,
    event: String,
    key: String,
    guard: Guard<'_>,
) -> Result<serde_json::Value> {
    let machines = machines();
    let fired = machines.fire(&name, &key, &event, |asked| {
        holds(&machines, &name, &key, asked, &guard)
    });
    machines.told(&name, &key, &fired).map_err(failure)
}

/// Put an instance in a state, whatever leads there.
#[napi(namespace = "machine", js_name = "set")]
pub fn set_state(name: String, key: String, state: String) -> Result<()> {
    machines().force_state(&name, &key, &state).map_err(failure)
}

/// A guard that is an expression, as `guards:` in a file has it.
#[napi(namespace = "machine")]
pub fn guard(name: String, guard: String, expression: String) {
    machines().register_expr_guard(name, guard, expression);
}

/// States and transitions that were reached, and those that were not.
#[napi(namespace = "machine")]
pub fn coverage() -> Result<serde_json::Value> {
    serde_json::to_value(machines().coverage()).map_err(failure)
}

/// Put every instance back where it started.
#[napi(namespace = "machine")]
pub fn reset() {
    machines().reset();
}
