//! How long something takes, as a file has it: `200ms`, `1.5s`, `2m`.

use std::time::Duration;

use serde::{Deserialize, Serialize};

/// A number and its unit: `us`, `ms`, `s`, `m` or `h`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DurationSpec(pub Duration);

impl DurationSpec {
    #[must_use]
    pub const fn as_duration(&self) -> Duration {
        self.0
    }
}

impl From<Duration> for DurationSpec {
    fn from(duration: Duration) -> Self {
        Self(duration)
    }
}

impl std::fmt::Display for DurationSpec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let micros = self.0.as_micros();
        if micros % 1000 == 0 {
            write!(f, "{}ms", micros / 1000)
        } else {
            write!(f, "{micros}us")
        }
    }
}

impl Serialize for DurationSpec {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for DurationSpec {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        parse_duration(&text)
            .map(Self)
            .map_err(serde::de::Error::custom)
    }
}

#[cfg(feature = "schema")]
impl schemars::JsonSchema for DurationSpec {
    fn schema_name() -> std::borrow::Cow<'static, str> {
        "Duration".into()
    }

    fn json_schema(_: &mut schemars::SchemaGenerator) -> schemars::Schema {
        schemars::json_schema!({
            "type": "string",
            "description": "How long, such as `200ms`, `1.5s` or `2m`",
            "pattern": r"^\s*[0-9]+(\.[0-9]+)?\s*(us|ms|s|m|h)\s*$",
        })
    }
}

/// Parse a duration such as `100ms`, `1.5s` or `500us`.
///
/// # Errors
///
/// Returns an error where the number or its unit is missing.
pub fn parse_duration(text: &str) -> crate::Result<Duration> {
    let wrong = || {
        crate::mp_err!(
            "`{text}` is no duration: write a number and its unit, such as `200ms`, `1.5s` or `2m`"
        )
    };
    let trimmed = text.trim();
    let at = trimmed
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .ok_or_else(wrong)?;
    let (number, unit) = trimmed.split_at(at);
    let micros = match unit.trim() {
        "us" => 1,
        "ms" => 1_000,
        "s" => 1_000_000,
        "m" => 60_000_000,
        "h" => 3_600_000_000_u64,
        _ => return Err(wrong()),
    };
    if let Ok(whole) = number.parse::<u64>() {
        return whole
            .checked_mul(micros)
            .map(Duration::from_micros)
            .ok_or_else(wrong);
    }
    let number: f64 = number.parse().map_err(|_| wrong())?;
    let unit = Duration::from_micros(micros).as_secs_f64();
    Duration::try_from_secs_f64(number * unit).map_err(|_| wrong())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn a_number_and_its_unit() {
        let of = |text: &str| parse_duration(text).unwrap();
        assert_eq!(of("500us"), Duration::from_micros(500));
        assert_eq!(of("100ms"), Duration::from_millis(100));
        assert_eq!(of("1.5s"), Duration::from_millis(1500));
        assert_eq!(of(" 2 m "), Duration::from_secs(120));
        assert_eq!(of("1h"), Duration::from_secs(3600));
        for wrong in [
            "",
            "100",
            "abc",
            "ms",
            "1.2.3s",
            "5 days",
            "99999999999999999h",
            "-1s",
        ] {
            assert!(parse_duration(wrong).is_err(), "{wrong}");
        }
    }

    #[test]
    fn it_is_written_as_it_is_read() {
        for text in ["200ms", "1500ms", "250us"] {
            let read = DurationSpec(parse_duration(text).unwrap());
            assert_eq!(read.to_string(), text);
        }
    }
}
