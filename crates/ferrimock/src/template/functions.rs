//! Custom Tera function registration

use rand::{RngExt, SeedableRng};
use std::hash::{DefaultHasher, Hash, Hasher};
use tera::{Kwargs, State, Tera, TeraResult, Value};

/// Register all custom Tera functions for mock templates
pub fn register_custom_functions(tera: &mut Tera) {
    register_builtins(tera);
    super::filters::register_all_filters(tera);
    super::fake_data::register_all_functions(tera);
    super::store::register_all_functions(tera);
    super::machine::register_all_functions(tera);
    super::entities::register_all_functions(tera);
    #[cfg(feature = "uploads")]
    super::uploads::register_all_functions(tera);
    super::graphql_helpers::register_all_functions(tera);

    // Plugin functions registered by embedders via register_template_function()
    super::plugin::apply_plugins(tera);
}

/// Register the four Tera-1-compatible built-ins (`json_encode`, `date`, `now`,
/// `get_random`) natively over `serde_json` and `jiff`, avoiding `tera-contrib`
/// and its ICU4X transitive dependency tree.
fn register_builtins(tera: &mut Tera) {
    tera.register_filter("json_encode", json_encode);
    tera.register_filter("json_value", json_value);
    tera.register_filter("date", date_filter);
    tera.register_function("now", now_function);
    tera.register_function("get_random", get_random);
}

#[allow(clippy::needless_pass_by_value)]
fn json_encode(value: Value, kwargs: Kwargs, _state: &State<'_>) -> TeraResult<String> {
    let pretty = kwargs.get::<bool>("pretty")?.unwrap_or(false);
    let json_val = super::convert::to_json(&value);
    if pretty {
        serde_json::to_string_pretty(&json_val)
    } else {
        serde_json::to_string(&json_val)
    }
    .map_err(|e| tera::Error::message(format!("json_encode failed: {e}")))
}

/// The JSON of a value that arrived as text, as a capture or a query parameter does:
/// `42` and `true` are what they say, and anything else is a string.
#[must_use]
pub fn json_value_of(text: &str) -> String {
    let says = serde_json::from_str::<serde_json::Value>(text);
    if says.is_ok_and(|says| says.is_number() || says.is_boolean()) {
        text.trim().to_owned()
    } else {
        serde_json::Value::from(text).to_string()
    }
}

#[allow(clippy::needless_pass_by_value)]
fn json_value(value: Value, kwargs: Kwargs, state: &State<'_>) -> TeraResult<String> {
    match value.as_str() {
        Some(text) => Ok(json_value_of(text)),
        None => json_encode(value, kwargs, state),
    }
}

#[allow(clippy::needless_pass_by_value)]
fn date_filter(value: Value, kwargs: Kwargs, _state: &State<'_>) -> TeraResult<String> {
    let format = kwargs
        .get::<String>("format")?
        .unwrap_or_else(|| "%Y-%m-%d".to_string());
    let timezone = kwargs.get::<String>("timezone")?;

    let ts = if let Some(s) = value.as_str() {
        s.parse::<jiff::Timestamp>()
            .or_else(|_| {
                s.parse::<jiff::civil::DateTime>()
                    .and_then(|dt| jiff::tz::Offset::UTC.to_timestamp(dt))
            })
            .or_else(|_| {
                s.parse::<jiff::civil::Date>()
                    .and_then(|d| jiff::tz::Offset::UTC.to_timestamp(d.at(0, 0, 0, 0)))
            })
            .map_err(|e| tera::Error::message(format!("date: cannot parse {s:?}: {e}")))?
    } else if let Some(secs) = value.as_i64() {
        jiff::Timestamp::from_second(secs).map_err(|e| {
            tera::Error::message(format!("date: timestamp {secs} out of range: {e}"))
        })?
    } else {
        return Err(tera::Error::message(
            "date: expected an RFC 3339 date/time string or Unix timestamp integer",
        ));
    };

    let tz = match timezone.as_deref() {
        None | Some("UTC" | "utc" | "Etc/UTC") => jiff::tz::TimeZone::UTC,
        Some(name) => jiff::tz::TimeZone::get(name)
            .map_err(|e| tera::Error::message(format!("date: unknown timezone {name:?}: {e}")))?,
    };

    let zoned = ts.to_zoned_datetime(tz);
    jiff::fmt::strtime::format(&format, &zoned)
        .map_err(|e| tera::Error::message(format!("date: invalid format {format:?}: {e}")))
}

#[allow(clippy::needless_pass_by_value)]
fn now_function(kwargs: Kwargs, _state: &State<'_>) -> TeraResult<Value> {
    let utc = kwargs.get::<bool>("utc")?.unwrap_or(true);
    let timestamp = kwargs.get::<bool>("timestamp")?.unwrap_or(false);
    let timestamp_nanos = kwargs.get::<bool>("timestamp_nanos")?.unwrap_or(false);
    let now = jiff::Timestamp::now();

    if timestamp {
        return Ok(Value::from(now.as_second()));
    }
    if timestamp_nanos {
        let nanos = i64::try_from(now.as_nanosecond()).map_err(|e| {
            tera::Error::message(format!("now: nanosecond timestamp overflow: {e}"))
        })?;
        return Ok(Value::from(nanos));
    }

    if utc {
        Ok(Value::from(crate::rfc3339::with_utc_offset(now)))
    } else {
        Ok(Value::from(
            now.to_zoned_datetime(jiff::tz::TimeZone::system())
                .to_string(),
        ))
    }
}

/// `get_random`, drawing from the ferrimock stream when unseeded so a global
/// seed makes it reproducible, and `StdRng` when given an explicit `seed`.
// Tera fixes the signature; `kwargs` cannot be taken by reference.
#[allow(clippy::needless_pass_by_value)]
fn get_random(kwargs: Kwargs, _state: &State<'_>) -> TeraResult<i64> {
    let start = kwargs.must_get::<i64>("start")?;
    let end = kwargs.must_get::<i64>("end")?;

    if start >= end {
        return Err(tera::Error::message(format!(
            "get_random: `start` ({start}) must be less than `end` ({end})."
        )));
    }

    match kwargs.get::<String>("seed")? {
        Some(seed) => {
            let mut hasher = DefaultHasher::new();
            seed.hash(&mut hasher);
            let mut rng = rand::rngs::StdRng::seed_from_u64(hasher.finish());
            Ok(rng.random_range(start..end))
        }
        None => Ok(crate::fake_data::rng::rng().random_range(start..end)),
    }
}
