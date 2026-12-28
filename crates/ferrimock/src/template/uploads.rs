//! `presign(…)` and `presign_form(…)`: what a server gives to a client that is
//! to send a file, for a mock of that server.

use serde_json::Value;
use tera::{Kwargs, State, TeraResult};

use crate::storage::sign;

/// The `url` of a call, with the host of the request where it is only a path.
fn whole_url(url: Option<Value>, state: &State<'_>) -> TeraResult<String> {
    let Some(Value::String(url)) = url else {
        return Err(tera::Error::message(
            "it needs a `url`, such as `/files/a.png`",
        ));
    };
    if url.contains("://") {
        return Ok(url);
    }
    let header = |name: &str| {
        let headers = state.get::<tera::Value>("headers").ok()??;
        let held = headers.as_map()?.iter().find_map(|(held, value)| {
            let is_it = held.to_string().eq_ignore_ascii_case(name);
            is_it.then(|| value.as_str().map(str::to_string))
        });
        held.flatten()
    };
    let host = header("host").ok_or_else(|| {
        tera::Error::message(format!("`{url}` needs a host, since the request has none"))
    })?;
    let scheme = header("x-forwarded-proto").unwrap_or_else(|| "http".into());
    Ok(format!("{scheme}://{host}{url}"))
}

fn call<T: serde::de::DeserializeOwned, R>(
    kwargs: &Kwargs,
    state: &State<'_>,
    sign: impl Fn(&str, &T) -> crate::Result<R>,
) -> TeraResult<R> {
    let mut args = super::convert::kwargs_to_args(kwargs);
    let url = whole_url(args.remove("url"), state)?;
    let args = args.into_iter().collect::<serde_json::Map<_, _>>();
    crate::config::from_code(args.into(), &[])
        .and_then(|wanted| sign(&url, &wanted))
        .map_err(|e| tera::Error::message(e.to_string()))
}

pub fn register_all_functions(tera: &mut tera::Tera) {
    // presign(url, method="PUT", expires="15m", type=None)
    tera.register_function(
        "presign",
        |kwargs: Kwargs, state: &State<'_>| -> TeraResult<String> {
            call(&kwargs, state, sign::presign)
        },
    );
    // presign_form(url, key="${filename}", expires="15m", max_size=None, type=None)
    tera.register_function(
        "presign_form",
        |kwargs: Kwargs, state: &State<'_>| -> TeraResult<tera::Value> {
            call(&kwargs, state, sign::presign_form).map(super::convert::to_tera)
        },
    );
}
