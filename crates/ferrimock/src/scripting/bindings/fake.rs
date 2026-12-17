//! `fake.*` — calls the fake data generator registry directly.
//!
//! Scripts see every generator (115+ built-ins plus anything an embedder added
//! via [`crate::template::register_template_function`]) because both this
//! binding and the Tera layer are consumers of the same registry.
//!
//! The JS surface is a `Proxy`: `fake.email()` forwards to the host as
//! `__ferrimock_fake("email", args)`, which resolves `fake_email` first
//! (the template naming convention) and the bare name second (`uuid`, plus
//! embedder extensions registered without the prefix).

// rquickjs `Func` targets must take FromJs params owned and the
// injected `Ctx` by value.
#![allow(clippy::needless_pass_by_value)]

use std::collections::HashMap;

use rquickjs::function::{Func, Opt};
use rquickjs::{Ctx, Function, Object, Value};

use crate::template::fake_data::{Args, Generator};

fn extract_args(args: Opt<Value<'_>>) -> rquickjs::Result<Args> {
    match args.0 {
        Some(v) if !v.is_undefined() && !v.is_null() => ferrijs_serde::from_value(v).map_err(|e| {
            rquickjs::Error::new_from_js_message("ferrimock", "TypeError", e.to_string())
        }),
        _ => Ok(HashMap::new()),
    }
}

fn call_generator<'js>(
    ctx: &Ctx<'js>,
    name: &str,
    generator: Generator,
    args: Opt<Value<'js>>,
) -> rquickjs::Result<Value<'js>> {
    let args = extract_args(args)?;
    let result = generator(&args).map_err(|e| {
        rquickjs::Error::new_from_js_message("ferrimock", "Error", format!("fake.{name}: {e}"))
    })?;
    // Not `ferrijs_serde::to_value`: safe number walker handles every scalar cleanly.
    ferrijs::value::json_to_js(ctx, &result)
}

fn fake_call<'js>(
    ctx: Ctx<'js>,
    name: String,
    args: Opt<Value<'js>>,
) -> rquickjs::Result<Value<'js>> {
    let args = extract_args(args)?;

    let prefixed = format!("fake_{name}");
    let result = if let Some(generator) = crate::template::fake_data::generator(&prefixed)
        .or_else(|| crate::template::fake_data::generator(&name))
    {
        generator(&args)
    } else if let Some(plugin) = crate::template::plugin::lookup(&prefixed)
        .or_else(|| crate::template::plugin::lookup(&name))
    {
        plugin.call(&args)
    } else {
        return Err(rquickjs::Error::new_from_js_message(
            "ferrimock",
            "Error",
            format!("unknown fake data generator: {name}"),
        ));
    };

    let result = result.map_err(|e| {
        rquickjs::Error::new_from_js_message("ferrimock", "Error", format!("fake.{name}: {e}"))
    })?;

    ferrijs::value::json_to_js(&ctx, &result)
}

const FAKE_PROXY: &str = r"
globalThis.fake = new Proxy(globalThis.__ferrimock_fake_builtins, {
    get: (target, prop) => {
        if (typeof prop !== 'string') { return undefined; }
        const existing = target[prop];
        if (existing !== undefined) { return existing; }
        const fn = (args) => __ferrimock_fake(prop, args);
        target[prop] = fn;
        return fn;
    },
});
delete globalThis.__ferrimock_fake_builtins;
";

pub fn install<'js>(ctx: &Ctx<'js>) -> rquickjs::Result<()> {
    // Pre-bind every built-in generator directly onto the target object so
    // `fake.email()` / `fake.uuid()` calls the native function pointer directly
    // without allocating a JS wrapper closure or formatting `fake_{name}` per call.
    let builtins = Object::new(ctx.clone())?;
    for (&full_name, &generator) in crate::template::fake_data::registry() {
        let short_name = full_name.strip_prefix("fake_").unwrap_or(full_name);
        let bound = Function::new(ctx.clone(), move |ctx: Ctx<'js>, args: Opt<Value<'js>>| {
            call_generator(&ctx, short_name, generator, args)
        })?;
        builtins.set(short_name, bound)?;
        if short_name != full_name {
            let bound_full =
                Function::new(ctx.clone(), move |ctx: Ctx<'js>, args: Opt<Value<'js>>| {
                    call_generator(&ctx, full_name, generator, args)
                })?;
            builtins.set(full_name, bound_full)?;
        }
    }

    ctx.globals().set("__ferrimock_fake_builtins", builtins)?;
    ctx.globals()
        .set("__ferrimock_fake", Func::from(fake_call))?;
    ctx.eval::<(), _>(FAKE_PROXY)?;
    Ok(())
}
