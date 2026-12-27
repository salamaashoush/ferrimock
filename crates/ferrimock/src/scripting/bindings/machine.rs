//! `machine.*` — QuickJS bindings for inspecting, driving, and guarding state
//! machines declared on the active [`crate::core::machine::Machines`].
//!
//! Resolves the active [`Machines`] instance in order:
//! 1. An explicit handle bound to this QuickJS context via [`bind_machines`]
//!    (e.g. by an embedder draining mocks into an isolated `MockRegistry`).
//! 2. The current [`crate::template::ScopedTemplateRuntime`] or process-global
//!    [`crate::template::get_global_machines`].

// A function of a script's takes its arguments and `Ctx` by value.
#![allow(clippy::needless_pass_by_value)]

use std::sync::{Arc, Weak};

use ferrijs::host;
use ferrijs::host::Saved;
use ferrijs::js::{CatchResultExt, Ctx, Function, Object, Opt, OrThrow, Value};
use ferrijs::value::error;
use ferrijs::value::type_error;
use rustc_hash::FxHashMap;

use crate::core::machine::{Fired, Machines};

/// The [`Machines`] an embedder with an isolated [`crate::engine::MockRegistry`] bound
/// this realm to.
#[derive(Clone)]
struct BoundMachines(Arc<Machines>);

type Guards = FxHashMap<(String, String), Saved<Function<'static>>>;

/// JS callback guards registered via `machine.guard(name, guardName, fn)`.
///
/// Evaluated synchronously on the VM thread inside `machine.fire` /
/// `machine.can` without re-entering the VM scheduler (preventing deadlocks).
#[derive(Default)]
struct JsGuards {
    /// Set on the global `machine`. They stay when the realm is bound to other
    /// machines, since a script sets them before its mocks are drained.
    realm: Guards,
    /// Set on a [`machine_object`], for its machines only: two browser contexts
    /// may have a machine of the same name.
    own: Vec<(Weak<Machines>, Guards)>,
}

/// Bind a specific [`Machines`] handle to this QuickJS context so `machine.*`
/// calls operate on it instead of the process-global singleton.
pub fn bind_machines(ctx: &Ctx<'_>, machines: Arc<Machines>) {
    host::set(ctx, BoundMachines(machines));
}

fn resolve_machines(ctx: &Ctx<'_>) -> Arc<Machines> {
    host::get::<BoundMachines>(ctx)
        .map_or_else(crate::template::machine::active_machines, |bound| bound.0)
}

/// What a `machine` object of a script works on.
#[derive(Clone)]
enum Source {
    /// Whatever its realm is bound to when a function is called.
    Realm,
    One(Arc<Machines>),
}

impl Source {
    fn machines(&self, ctx: &Ctx<'_>) -> Arc<Machines> {
        match self {
            Self::Realm => resolve_machines(ctx),
            Self::One(machines) => Arc::clone(machines),
        }
    }

    /// The guards set on this object, if there are any.
    fn guards<R>(&self, ctx: &Ctx<'_>, read: impl FnOnce(&Guards) -> R) -> Option<R> {
        host::with(ctx, |table: &mut JsGuards| match self {
            Self::Realm => Some(read(&table.realm)),
            Self::One(machines) => table
                .own
                .iter()
                .find(|(of, _)| of.ptr_eq(&Arc::downgrade(machines)))
                .map(|(_, guards)| read(guards)),
        })?
    }

    fn change_guards(&self, ctx: &Ctx<'_>, change: impl FnOnce(&mut Guards)) {
        host::with_or_default(ctx, |table: &mut JsGuards| match self {
            Self::Realm => change(&mut table.realm),
            Self::One(machines) => {
                table.own.retain(|(of, _)| of.strong_count() > 0);
                let of = Arc::downgrade(machines);
                if let Some((_, guards)) = table.own.iter_mut().find(|(held, _)| held.ptr_eq(&of)) {
                    change(guards);
                } else {
                    let mut guards = Guards::default();
                    change(&mut guards);
                    table.own.push((of, guards));
                }
            }
        });
    }
}

/// Standard JS truthiness check for a guard callback's return value.
fn is_js_truthy(val: &Value<'_>) -> bool {
    if val.is_undefined() || val.is_null() {
        return false;
    }
    if let Some(b) = val.as_bool() {
        return b;
    }
    if let Some(i) = val.as_int() {
        return i != 0;
    }
    if let Some(f) = val.as_float() {
        return f != 0.0 && !f.is_nan();
    }
    if let Some(s) = val.as_string() {
        return s.to_string().is_ok_and(|text| !text.is_empty());
    }
    true
}

/// Evaluate a JS callback guard registered in this context, if any.
/// Fails closed (`Some(false)`) if the guard throws.
fn try_eval_js_guard(
    ctx: &Ctx<'_>,
    source: &Source,
    machine: &str,
    guard_name: &str,
    key: &str,
) -> Option<bool> {
    let name = (machine.to_string(), guard_name.to_string());
    let persistent = source.guards(ctx, |guards| guards.get(&name).cloned())??;
    let Ok(func) = persistent.restore(ctx) else {
        return Some(false);
    };
    match func.call::<_, Value<'_>>((key,)).catch(ctx) {
        Ok(val) => Some(is_js_truthy(&val)),
        Err(err) => {
            tracing::debug!(
                machine = %machine,
                guard = %guard_name,
                error = ?err,
                "QuickJS machine guard threw; failing closed"
            );
            Some(false)
        }
    }
}

fn eval_guard_in_ctx(
    ctx: &Ctx<'_>,
    source: &Source,
    machines: &Machines,
    machine: &str,
    guard_name: &str,
    key: &str,
) -> bool {
    if let Some(js_verdict) = try_eval_js_guard(ctx, source, machine, guard_name, key) {
        return js_verdict;
    }
    machines.evaluate_guard(machine, guard_name, key, None)
}

/// `machine.state(name, key?) -> string | undefined`
fn machine_state<'js>(
    source: &Source,
    ctx: Ctx<'js>,
    name: String,
    key: Opt<Option<String>>,
) -> ferrijs::js::Result<Value<'js>> {
    let key = key.0.flatten().unwrap_or_default();
    match source.machines(&ctx).state_of(&name, &key) {
        Some(state) => Ok(ferrijs::js::String::from_str(ctx, state.as_str())?.into_value()),
        None => Ok(Value::new_undefined(ctx)),
    }
}

/// `machine.can(name, event, key?) -> boolean`
fn machine_can(
    source: &Source,
    ctx: Ctx<'_>,
    name: String,
    event: String,
    key: Opt<Option<String>>,
) -> bool {
    let key = key.0.flatten().unwrap_or_default();
    let machines = source.machines(&ctx);
    let Some(declared) = machines.get(&name) else {
        return false;
    };
    let Some(at) = machines.state_of(&name, &key) else {
        return false;
    };
    let Some(edge) = declared.edge(at.as_str(), &event) else {
        return false;
    };
    edge.guard
        .as_deref()
        .is_none_or(|guard| eval_guard_in_ctx(&ctx, source, &machines, &name, guard, &key))
}

/// `machine.fire(name, event, key?) -> { ok, status, from, to?, guard?, allowed? }`
fn machine_fire<'js>(
    source: &Source,
    ctx: Ctx<'js>,
    name: String,
    event: String,
    key: Opt<Option<String>>,
) -> ferrijs::js::Result<Value<'js>> {
    let key = key.0.flatten().unwrap_or_default();
    let machines = source.machines(&ctx);
    let outcome = match machines.fire(&name, &key, &event, |guard| {
        eval_guard_in_ctx(&ctx, source, &machines, &name, guard, &key)
    }) {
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
            "allowed": machines.allowed_events(&name, &key),
        }),
        Fired::Refused { from, guard } => serde_json::json!({
            "ok": false,
            "status": "refused",
            "from": from.as_str(),
            "guard": guard.as_str(),
        }),
        Fired::NoSuchMachine => {
            return Err(error(&ctx, format!("no machine `{name}` is declared")));
        }
    };
    ferrijs::value::json_to_js(&ctx, &outcome)
}

/// `machine.set(name, key, state)` or keyless `machine.set(name, state)`
fn machine_set(
    source: &Source,
    ctx: Ctx<'_>,
    name: String,
    key_or_state: String,
    maybe_state: Opt<Option<String>>,
) -> ferrijs::js::Result<()> {
    let (key, state) = match maybe_state.0.flatten() {
        Some(state) => (key_or_state, state),
        None => (String::new(), key_or_state),
    };
    source
        .machines(&ctx)
        .force_state(&name, &key, &state)
        .or_throw(&ctx)
}

/// `machine.guard(name, guardName, exprOrFn)`
///
/// Accepts either a declarative Tera boolean expression string (registered on
/// `Machines` for all lanes) or a JS predicate function `(key) => boolean`.
fn machine_guard<'js>(
    source: &Source,
    ctx: Ctx<'js>,
    name: String,
    guard_name: String,
    expr_or_fn: Value<'js>,
) -> ferrijs::js::Result<()> {
    if let Some(s) = expr_or_fn.as_string() {
        let expr = s.to_string()?;
        source.change_guards(&ctx, |guards| {
            guards.remove(&(name.clone(), guard_name.clone()));
        });
        source
            .machines(&ctx)
            .register_expr_guard(name, guard_name, expr);
        return Ok(());
    }
    if let Some(func) = expr_or_fn.into_function() {
        let persistent = Saved::save(&ctx, func);
        source.change_guards(&ctx, |guards| {
            guards.insert((name, guard_name), persistent);
        });
        return Ok(());
    }
    Err(type_error(
        &ctx,
        "machine.guard expects a Tera expression string or predicate function",
    ))
}

/// `machine.reset()` — reset all machine instances and transition coverage.
fn machine_reset(source: &Source, ctx: Ctx<'_>) {
    source.machines(&ctx).reset();
}

/// `machine.coverage() -> { reachedStates, unreachedStates, takenEdges, untakenEdges }`
fn machine_coverage<'js>(source: &Source, ctx: Ctx<'js>) -> ferrijs::js::Result<Value<'js>> {
    let cov = source.machines(&ctx).coverage();
    let json = serde_json::to_value(cov).or_throw(&ctx)?;
    ferrijs::value::json_to_js(&ctx, &json)
}

/// A `machine` object over one set of machines, for an embedder that has several
/// in a realm, such as one for each browser context.
pub fn machine_object<'js>(
    ctx: &Ctx<'js>,
    machines: Arc<Machines>,
) -> ferrijs::js::Result<Object<'js>> {
    object(ctx, &Source::One(machines))
}

fn object<'js>(ctx: &Ctx<'js>, source: &Source) -> ferrijs::js::Result<Object<'js>> {
    let machine = Object::new(ctx.clone())?;
    let on = || source.clone();

    let from = on();
    let state = move |ctx: Ctx<'js>, name: String, key: Opt<Option<String>>| {
        machine_state(&from, ctx, name, key)
    };
    machine.set("state", Function::new(ctx.clone(), state)?)?;
    let from = on();
    let can = move |ctx: Ctx<'js>, name: String, event: String, key: Opt<Option<String>>| {
        machine_can(&from, ctx, name, event, key)
    };
    machine.set("can", Function::new(ctx.clone(), can)?)?;
    let from = on();
    let fire = move |ctx: Ctx<'js>, name: String, event: String, key: Opt<Option<String>>| {
        machine_fire(&from, ctx, name, event, key)
    };
    machine.set("fire", Function::new(ctx.clone(), fire)?)?;
    let from = on();
    let set =
        move |ctx: Ctx<'js>, name: String, key_or_state: String, state: Opt<Option<String>>| {
            machine_set(&from, ctx, name, key_or_state, state)
        };
    machine.set("set", Function::new(ctx.clone(), set)?)?;
    let from = on();
    let guard = move |ctx: Ctx<'js>, name: String, guard_name: String, guard: Value<'js>| {
        machine_guard(&from, ctx, name, guard_name, guard)
    };
    machine.set("guard", Function::new(ctx.clone(), guard)?)?;
    let from = on();
    let reset = move |ctx: Ctx<'js>| machine_reset(&from, ctx);
    machine.set("reset", Function::new(ctx.clone(), reset)?)?;
    let from = on();
    let coverage = move |ctx: Ctx<'js>| machine_coverage(&from, ctx);
    machine.set("coverage", Function::new(ctx.clone(), coverage)?)?;
    Ok(machine)
}

pub fn install(ctx: &Ctx<'_>) -> ferrijs::js::Result<()> {
    ctx.globals().set("machine", object(ctx, &Source::Realm)?)
}
