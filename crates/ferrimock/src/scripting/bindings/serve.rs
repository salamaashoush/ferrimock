//! `serve()`: routes that the engine answers itself. And `presign()`, for those of
//! `serve("uploads")`.

// A function of a script's takes its arguments and `Ctx` by value.
#![allow(clippy::needless_pass_by_value)]

use ferrijs::js::{Class, Ctx, Func, Opt, OrThrow, Value};
use ferrijs::value::type_error;

use super::handler::{Handler, ready};
use crate::storage::sign;

/// `serve(Order, { at: "/v1/orders" })`
fn serve<'js>(
    ctx: Ctx<'js>,
    what: Value<'js>,
    options: Value<'js>,
) -> ferrijs::js::Result<Vec<Class<'js, Handler>>> {
    let name = match what.as_object() {
        Some(of) => of.get::<_, Option<String>>("type")?,
        None => what
            .as_string()
            .map(ferrijs::js::String::to_string)
            .transpose()?,
    };
    let name = name.ok_or_else(|| {
        type_error(
            &ctx,
            "`serve()` takes a type that `world.define()` gave, or a name",
        )
    })?;
    let options = ferrijs_serde::from_value(options).or_throw(&ctx)?;
    let world = super::world::world_of(&ctx);
    let mocks = crate::config::served_from_code(&name, options, &world).or_throw(&ctx)?;
    ready(&ctx, mocks)
}

/// Read the options of `presign()` and `presignForm()`.
fn wanted<T: serde::de::DeserializeOwned + Default>(
    ctx: &Ctx<'_>,
    options: Option<Value<'_>>,
) -> ferrijs::js::Result<T> {
    match options.filter(|options| !options.is_undefined()) {
        Some(options) => {
            let options = ferrijs_serde::from_value(options).or_throw(ctx)?;
            crate::config::from_code(options, &[]).or_throw(ctx)
        }
        None => Ok(T::default()),
    }
}

/// `presign(url, { method: "PUT", expires: "15m" })`
fn presign<'js>(
    ctx: Ctx<'js>,
    url: String,
    options: Opt<Value<'js>>,
) -> ferrijs::js::Result<String> {
    sign::presign(&url, &wanted(&ctx, options.0)?).or_throw(&ctx)
}

/// `presignForm(url, { key: "photos/${filename}", maxSize: "5MB" })`
fn presign_form<'js>(
    ctx: Ctx<'js>,
    url: String,
    options: Opt<Value<'js>>,
) -> ferrijs::js::Result<Value<'js>> {
    let form = sign::presign_form(&url, &wanted(&ctx, options.0)?).or_throw(&ctx)?;
    ferrijs::value::json_to_js(&ctx, &form)
}

pub fn install(ctx: &Ctx<'_>) -> ferrijs::js::Result<()> {
    ctx.globals().set("presign", Func::from(presign))?;
    ctx.globals().set("presignForm", Func::from(presign_form))?;
    ctx.globals().set("serve", Func::from(serve))
}
