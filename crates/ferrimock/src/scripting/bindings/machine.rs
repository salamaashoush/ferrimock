//! `machine.*` — QuickJS bindings for inspecting, driving, and guarding state
//! machines declared on the active [`crate::core::machine::Machines`].
//!
//! Resolves the active [`Machines`] instance in order:
//! 1. An explicit handle bound to this QuickJS context via [`bind_machines`]
//!    (e.g. by an embedder draining mocks into an isolated `MockRegistry`).
//! 2. The current [`crate::template::ScopedTemplateRuntime`] or process-global
//!    [`crate::template::get_global_machines`].

// rquickjs `Func` targets must take FromJs params owned and the injected `Ctx`
// by value.
#![allow(clippy::needless_pass_by_value)]

use std::cell::RefCell;
use std::sync::{Arc, Weak};

use rquickjs::function::Opt;
use rquickjs::{CatchResultExt, Ctx, Function, Object, Persistent, Value};
use rustc_hash::FxHashMap;

use crate::core::machine::{Fired, Machines};

fn throw(message: impl std::fmt::Display) -> rquickjs::Error {
    rquickjs::Error::new_from_js_message("ferrimock", "Error", message.to_string())
}

fn throw_type(message: impl std::fmt::Display) -> rquickjs::Error {
    rquickjs::Error::new_from_js_message("ferrimock", "TypeError", message.to_string())
}

/// Optional per-context [`Machines`] handle bound by embedders sharing a
/// `ferrijs::Runtime` with an isolated [`crate::engine::MockRegistry`].
struct ScopedMachinesUd(RefCell<Arc<Machines>>);

// SAFETY: holds only `'static` `Arc<Machines>` data, so re-stating the unused
// `'js` lifetime is sound.
#[allow(unsafe_code)]
unsafe impl rquickjs::JsLifetime<'_> for ScopedMachinesUd {
    type Changed<'to> = ScopedMachinesUd;
}

type Guards = FxHashMap<(String, String), Persistent<Function<'static>>>;

/// JS callback guards registered via `machine.guard(name, guardName, fn)`.
///
/// Evaluated synchronously on the VM thread inside `machine.fire` /
/// `machine.can` without re-entering the VM scheduler (preventing deadlocks).
#[derive(Default)]
struct JsGuardTableUd {
    /// Set on the global `machine`. They stay when the realm is bound to other
    /// machines, since a script sets them before its mocks are drained.
    realm: RefCell<Guards>,
    /// Set on a [`machine_object`], for its machines only: two browser contexts
    /// may have a machine of the same name.
    own: RefCell<Vec<(Weak<Machines>, Guards)>>,
}

// SAFETY: holds only `'static` `Persistent<Function<'static>>` handles, so
// re-stating the unused `'js` lifetime is sound.
#[allow(unsafe_code)]
unsafe impl rquickjs::JsLifetime<'_> for JsGuardTableUd {
    type Changed<'to> = JsGuardTableUd;
}

/// Bind a specific [`Machines`] handle to this QuickJS context so `machine.*`
/// calls operate on it instead of the process-global singleton.
pub fn bind_machines(ctx: &Ctx<'_>, machines: Arc<Machines>) {
    if let Some(ud) = ctx.userdata::<ScopedMachinesUd>() {
        *ud.0.borrow_mut() = machines;
        return;
    }
    let _ = ctx.store_userdata(ScopedMachinesUd(RefCell::new(machines)));
}

fn resolve_machines(ctx: &Ctx<'_>) -> Arc<Machines> {
    if let Some(ud) = ctx.userdata::<ScopedMachinesUd>() {
        return Arc::clone(&ud.0.borrow());
    }
    crate::template::machine::active_machines()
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
        let table = ctx.userdata::<JsGuardTableUd>()?;
        match self {
            Self::Realm => Some(read(&table.realm.borrow())),
            Self::One(machines) => table
                .own
                .borrow()
                .iter()
                .find(|(of, _)| of.ptr_eq(&Arc::downgrade(machines)))
                .map(|(_, guards)| read(guards)),
        }
    }

    fn change_guards(&self, ctx: &Ctx<'_>, change: impl FnOnce(&mut Guards)) {
        if ctx.userdata::<JsGuardTableUd>().is_none() {
            let _ = ctx.store_userdata(JsGuardTableUd::default());
        }
        let Some(table) = ctx.userdata::<JsGuardTableUd>() else {
            return;
        };
        match self {
            Self::Realm => change(&mut table.realm.borrow_mut()),
            Self::One(machines) => {
                let mut own = table.own.borrow_mut();
                own.retain(|(of, _)| of.strong_count() > 0);
                let of = Arc::downgrade(machines);
                if let Some((_, guards)) = own.iter_mut().find(|(held, _)| held.ptr_eq(&of)) {
                    change(guards);
                } else {
                    let mut guards = Guards::default();
                    change(&mut guards);
                    own.push((of, guards));
                }
            }
        }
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
    key: Opt<String>,
) -> rquickjs::Result<Value<'js>> {
    let key = key.0.unwrap_or_default();
    match source.machines(&ctx).state_of(&name, &key) {
        Some(state) => Ok(rquickjs::String::from_str(ctx, state.as_str())?.into_value()),
        None => Ok(Value::new_undefined(ctx)),
    }
}

/// `machine.can(name, event, key?) -> boolean`
fn machine_can(
    source: &Source,
    ctx: Ctx<'_>,
    name: String,
    event: String,
    key: Opt<String>,
) -> bool {
    let key = key.0.unwrap_or_default();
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
    key: Opt<String>,
) -> rquickjs::Result<Value<'js>> {
    let key = key.0.unwrap_or_default();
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
            return Err(throw(format!("no machine `{name}` is declared")));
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
    maybe_state: Opt<String>,
) -> rquickjs::Result<()> {
    let (key, state) = match maybe_state.0 {
        Some(state) => (key_or_state, state),
        None => (String::new(), key_or_state),
    };
    source
        .machines(&ctx)
        .force_state(&name, &key, &state)
        .map_err(throw)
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
) -> rquickjs::Result<()> {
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
        let persistent = Persistent::save(&ctx, func);
        source.change_guards(&ctx, |guards| {
            guards.insert((name, guard_name), persistent);
        });
        return Ok(());
    }
    Err(throw_type(
        "machine.guard expects a Tera expression string or predicate function",
    ))
}

/// `machine.reset()` — reset all machine instances and transition coverage.
fn machine_reset(source: &Source, ctx: Ctx<'_>) {
    source.machines(&ctx).reset();
}

/// `machine.coverage() -> { reachedStates, unreachedStates, takenEdges, untakenEdges }`
fn machine_coverage<'js>(source: &Source, ctx: Ctx<'js>) -> rquickjs::Result<Value<'js>> {
    let cov = source.machines(&ctx).coverage();
    let json = serde_json::to_value(cov).map_err(throw)?;
    ferrijs::value::json_to_js(&ctx, &json)
}

/// A `machine` object over one set of machines, for an embedder that has several
/// in a realm, such as one for each browser context.
pub fn machine_object<'js>(
    ctx: &Ctx<'js>,
    machines: Arc<Machines>,
) -> rquickjs::Result<Object<'js>> {
    object(ctx, &Source::One(machines))
}

fn object<'js>(ctx: &Ctx<'js>, source: &Source) -> rquickjs::Result<Object<'js>> {
    let machine = Object::new(ctx.clone())?;
    let on = || source.clone();

    let from = on();
    let state =
        move |ctx: Ctx<'js>, name: String, key: Opt<String>| machine_state(&from, ctx, name, key);
    machine.set("state", Function::new(ctx.clone(), state)?)?;
    let from = on();
    let can = move |ctx: Ctx<'js>, name: String, event: String, key: Opt<String>| {
        machine_can(&from, ctx, name, event, key)
    };
    machine.set("can", Function::new(ctx.clone(), can)?)?;
    let from = on();
    let fire = move |ctx: Ctx<'js>, name: String, event: String, key: Opt<String>| {
        machine_fire(&from, ctx, name, event, key)
    };
    machine.set("fire", Function::new(ctx.clone(), fire)?)?;
    let from = on();
    let set = move |ctx: Ctx<'js>, name: String, key_or_state: String, state: Opt<String>| {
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

pub fn install(ctx: &Ctx<'_>) -> rquickjs::Result<()> {
    ctx.globals().set("machine", object(ctx, &Source::Realm)?)
}
