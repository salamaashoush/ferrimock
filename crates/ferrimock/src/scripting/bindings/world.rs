//! `world.*` — a script reading and writing the engine's entity world.
//!
//! The same store a schema-derived route serves and a template reads, so a
//! handler that creates a user is answering the same question the spec's
//! `users` query answers. That is the whole reason the world is an engine
//! concept and not something a spec owns.
//!
//! Every call is synchronous: it is a `DashMap` read behind an `Arc`, so it
//! stays on the handler fast path with nothing to await.

// rquickjs `Func` targets must take FromJs params owned and the injected `Ctx`
// by value.
#![allow(clippy::needless_pass_by_value)]

use rquickjs::function::Opt;
use rquickjs::{Ctx, Function, Object, Value};
use serde_json::Value as JsonValue;

use std::cell::RefCell;
use std::sync::Arc;

use crate::core::{EntityQuery, World};

/// The world a realm was bound to.
struct RealmWorldUd(RefCell<Option<Bound>>);

struct Bound {
    world: Arc<World>,
    /// Somebody chose it, rather than a registry that happened to be filled.
    chosen: bool,
}

// SAFETY: holds only `'static` `Arc<World>` data, so re-stating the unused
// `'js` lifetime is sound.
#[allow(unsafe_code)]
unsafe impl rquickjs::JsLifetime<'_> for RealmWorldUd {
    type Changed<'to> = RealmWorldUd;
}

/// Have the global `world` of this realm be `world`, and no longer the one of
/// the process.
pub fn bind_world(ctx: &Ctx<'_>, world: Arc<World>) {
    set_bound(
        ctx,
        Some(Bound {
            world,
            chosen: true,
        }),
    );
}

/// Bind the world of a registry, unless the realm has one. A script that fills
/// the registries of several browser contexts must not see its records change
/// underneath it.
pub fn bind_registry_world(ctx: &Ctx<'_>, world: &Arc<World>) {
    if bound(ctx).is_none() {
        set_bound(
            ctx,
            Some(Bound {
                world: Arc::clone(world),
                chosen: false,
            }),
        );
    }
}

/// Let go of the world of a registry, so that the next test in a realm gets the
/// one of its own.
pub fn release_registry_world(ctx: &Ctx<'_>) {
    let chosen = ctx
        .userdata::<RealmWorldUd>()
        .is_none_or(|ud| ud.0.borrow().as_ref().is_none_or(|bound| bound.chosen));
    if !chosen {
        set_bound(ctx, None);
    }
}

fn bound(ctx: &Ctx<'_>) -> Option<Arc<World>> {
    let held = ctx.userdata::<RealmWorldUd>()?;
    let bound = held.0.borrow();
    bound.as_ref().map(|bound| Arc::clone(&bound.world))
}

fn set_bound(ctx: &Ctx<'_>, bound: Option<Bound>) {
    if let Some(held) = ctx.userdata::<RealmWorldUd>() {
        *held.0.borrow_mut() = bound;
        return;
    }
    let _ = ctx.store_userdata(RealmWorldUd(RefCell::new(bound)));
}

/// How `world.update` and `world.replace` change a record.
type Change = fn(&World, &str, &str, JsonValue) -> crate::Result<JsonValue>;

/// What a `world` object of a script reads and writes.
#[derive(Clone)]
enum Source {
    /// Whatever its realm is bound to when a function is called.
    Realm,
    One(Arc<World>),
}

impl Source {
    fn world(&self, ctx: &Ctx<'_>) -> Arc<World> {
        match self {
            Self::One(world) => Arc::clone(world),
            Self::Realm => bound(ctx).unwrap_or_else(crate::template::current_world),
        }
    }
}

fn throw(message: impl std::fmt::Display) -> rquickjs::Error {
    rquickjs::Error::new_from_js_message("ferrimock", "Error", message.to_string())
}

/// Hand JSON to the realm as native values. Not `ferrijs_serde::to_value`:
/// under `serde_json/arbitrary_precision` (forced workspace-wide by
/// rolldown) a number would arrive as the `$serde_json::private::Number`
/// map; the runtime's walker reads numbers through the safe accessors and
/// defines keys as own properties, so a `__proto__` field in an entity
/// lands as a field.
fn to_js<'js>(ctx: &Ctx<'js>, value: &JsonValue) -> rquickjs::Result<Value<'js>> {
    ferrijs::value::json_to_js(ctx, value)
}

/// Read a JS value as JSON.
///
/// Straight through `ferrijs_serde`, unlike the outbound direction: the
/// private-number token is only ever produced by serde_json's *Serialize*
/// impl, so reading into Rust never meets it.
fn from_js(value: Option<Value<'_>>, what: &str) -> rquickjs::Result<JsonValue> {
    match value.filter(|v| !v.is_undefined() && !v.is_null()) {
        None => Ok(JsonValue::Object(serde_json::Map::new())),
        Some(v) => match ferrijs_serde::from_value(v).map_err(throw)? {
            object @ JsonValue::Object(_) => Ok(object),
            _ => Err(throw(format!("{what} has to be an object"))),
        },
    }
}

/// `world.list(type, { filter, sort, skip, limit })`
fn query_from(options: Option<Value<'_>>) -> rquickjs::Result<EntityQuery> {
    let JsonValue::Object(options) = from_js(options, "options")? else {
        return Ok(EntityQuery::default());
    };

    let filter = match options.get("filter") {
        Some(JsonValue::Object(map)) => map.clone(),
        None | Some(JsonValue::Null) => serde_json::Map::new(),
        Some(_) => return Err(throw("`filter` has to be an object of field to value")),
    };

    // A string or an array of them, so `sort: "-createdAt"` and
    // `sort: ["kind", "-createdAt"]` both read naturally.
    let sort = match options.get("sort") {
        Some(JsonValue::String(one)) => vec![one.clone()],
        Some(JsonValue::Array(many)) => many
            .iter()
            .filter_map(|v| v.as_str().map(ToString::to_string))
            .collect(),
        _ => Vec::new(),
    };

    Ok(EntityQuery {
        filter,
        sort,
        skip: options
            .get("skip")
            .and_then(JsonValue::as_u64)
            .and_then(|n| usize::try_from(n).ok())
            .unwrap_or(0),
        limit: options
            .get("limit")
            .and_then(JsonValue::as_u64)
            .and_then(|n| usize::try_from(n).ok()),
    })
}

fn page<'js>(ctx: &Ctx<'js>, page: &crate::core::EntityPage) -> rquickjs::Result<Value<'js>> {
    to_js(
        ctx,
        &serde_json::json!({
            "records": page.records,
            "total": page.total,
            "hasNext": page.has_next,
            "hasPrevious": page.has_previous,
        }),
    )
}

#[cfg(not(feature = "spec"))]
fn define_types(
    _world: &Arc<World>,
    _types: Value<'_>,
    _options: Value<'_>,
) -> rquickjs::Result<()> {
    Err(throw(
        "`world.define` needs ferrimock built with the `spec` feature",
    ))
}

#[cfg(feature = "spec")]
fn define_types(world: &Arc<World>, types: Value<'_>, options: Value<'_>) -> rquickjs::Result<()> {
    let types = ferrijs_serde::from_value(types).map_err(throw)?;
    let options = ferrijs_serde::from_value(options).map_err(throw)?;
    world.add_types(types, options).map_err(throw)
}

/// A `world` object over one world, for an embedder that has several in a realm,
/// such as one for each browser context.
pub fn world_object<'js>(ctx: &Ctx<'js>, world: Arc<World>) -> rquickjs::Result<Object<'js>> {
    object(ctx, &Source::One(world))
}

fn object<'js>(ctx: &Ctx<'js>, source: &Source) -> rquickjs::Result<Object<'js>> {
    let world = Object::new(ctx.clone())?;
    let on = || source.clone();

    let from = on();
    world.set(
        "types",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>| -> rquickjs::Result<Value<'js>> {
                let names: Vec<String> = from
                    .world(&ctx)
                    .entities()
                    .into_iter()
                    .map(|name| name.to_string())
                    .collect();
                to_js(&ctx, &serde_json::json!(names))
            },
        )?,
    )?;
    let from = on();
    world.set(
        "count",
        Function::new(ctx.clone(), move |ctx: Ctx<'js>, entity: String| {
            from.world(&ctx).count(&entity)
        })?,
    )?;
    let from = on();
    world.set(
        "get",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, entity: String, key: String| -> rquickjs::Result<Value<'js>> {
                // `undefined` rather than an error: a miss is an ordinary answer, and a
                // handler wants `if (!user) return ...`.
                match from.world(&ctx).get(&entity, &key) {
                    Some(record) => to_js(&ctx, &record),
                    None => Ok(Value::new_undefined(ctx)),
                }
            },
        )?,
    )?;
    let from = on();
    world.set(
        "list",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>,
                  entity: String,
                  options: Opt<Value<'js>>|
                  -> rquickjs::Result<Value<'js>> {
                let query = query_from(options.0)?;
                let found = from.world(&ctx).list(&entity, &query).map_err(throw)?;
                page(&ctx, &found)
            },
        )?,
    )?;
    let from = on();
    world.set(
        "related",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>,
                  entity: String,
                  key: String,
                  field: String,
                  options: Opt<Value<'js>>|
                  -> rquickjs::Result<Value<'js>> {
                let query = query_from(options.0)?;
                let found = from
                    .world(&ctx)
                    .related(&entity, &key, &field, &query)
                    .map_err(throw)?;
                page(&ctx, &found)
            },
        )?,
    )?;
    let from = on();
    world.set(
        "create",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>,
                  entity: String,
                  values: Opt<Value<'js>>|
                  -> rquickjs::Result<Value<'js>> {
                let values = from_js(values.0, "values")?;
                let created = from.world(&ctx).create(&entity, values).map_err(throw)?;
                to_js(&ctx, &created)
            },
        )?,
    )?;
    let changes: [(&str, Change); 2] = [
        ("update", |world, entity, key, values| {
            world.update(entity, key, values)
        }),
        ("replace", |world, entity, key, values| {
            world.replace(entity, key, values)
        }),
    ];
    for (name, change) in changes {
        let from = on();
        world.set(
            name,
            Function::new(
                ctx.clone(),
                move |ctx: Ctx<'js>,
                      entity: String,
                      key: String,
                      values: Opt<Value<'js>>|
                      -> rquickjs::Result<Value<'js>> {
                    let values = from_js(values.0, "values")?;
                    let changed =
                        change(&from.world(&ctx), &entity, &key, values).map_err(throw)?;
                    to_js(&ctx, &changed)
                },
            )?,
        )?;
    }
    let from = on();
    world.set(
        "delete",
        Function::new(
            ctx.clone(),
            move |ctx: Ctx<'js>, entity: String, key: String| -> rquickjs::Result<()> {
                from.world(&ctx).delete(&entity, &key).map_err(throw)
            },
        )?,
    )?;
    let from = on();
    world.set(
        "reset",
        Function::new(ctx.clone(), move |ctx: Ctx<'js>| from.world(&ctx).reset())?,
    )?;

    let from = on();
    let define_types = Function::new(
        ctx.clone(),
        move |ctx: Ctx<'js>, types: Value<'js>, options: Value<'js>| -> rquickjs::Result<()> {
            define_types(&from.world(&ctx), types, options)
        },
    )?;
    let define: Function<'js> = ctx.eval(include_str!("define.js"))?;
    let define: Function<'js> = define.call((world.clone(), define_types))?;
    world.set("define", define)?;
    Ok(world)
}

pub fn install(ctx: &Ctx<'_>) -> rquickjs::Result<()> {
    ctx.globals().set("world", object(ctx, &Source::Realm)?)
}
