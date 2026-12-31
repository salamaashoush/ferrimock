//! Reading and writing YAML, with one set of options for everybody.
//!
//! Mock files are YAML 1.2: `on` is a key and `no` is text. A number is what is
//! written like one; `0755`, `1_000` and `0XFF` stay text, as phone numbers,
//! codes and ids should.

use serde::Serialize;
use serde::de::DeserializeOwned;

/// Why text is not the YAML that was expected. Says where.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub struct Error(String);

/// Deeper than any schema, and shallow enough for the stack of a worker.
const MAX_DEPTH: usize = 200;

fn read_options() -> serde_saphyr::Options {
    serde_saphyr::options! {
        // Recordings are large, and a mock file is no hostile input. What a
        // small file can blow up to stays limited: the depth, and the aliases.
        budget: serde_saphyr::budget! {
            max_depth: MAX_DEPTH,
            max_events: usize::MAX,
            max_nodes: usize::MAX,
            max_total_scalar_bytes: usize::MAX,
        },
        strict_booleans: true,
        null_as_string: true,
        leading_zero_numbers_as_strings: true,
        allow_numeric_underscores: false,
        lowercase_radix_prefixes_only: true,
    }
}

/// Read `T` through one kind of reader, whatever `reader` is.
///
/// Serde compiles the code that reads a type once for each reader it is used
/// with, and that of a mock file is a megabyte. Wrap what looks into the
/// document, such as `serde_ignored`, before it comes here.
pub(crate) fn read_erased<'de, T, D>(reader: D) -> Result<T, D::Error>
where
    T: DeserializeOwned,
    D: serde::Deserializer<'de>,
{
    let mut reader = <dyn erased_serde::Deserializer<'_>>::erase(reader);
    erased_serde::deserialize(&mut reader).map_err(serde::de::Error::custom)
}

/// The message of an error, which says where it is once.
///
/// An error that comes through [`read_erased`] is text to the YAML reader, which
/// adds a place at each level that the error leaves. The first is the innermost.
fn message(error: &serde_saphyr::Error) -> String {
    let mut text = error.without_snippet().to_string();
    while let Some(rest) = without_place(&text)
        && without_place(rest).is_some()
    {
        text.truncate(rest.len());
    }
    text
}

/// `text` without the ` at line 1, column 2` that it ends with.
fn without_place(text: &str) -> Option<&str> {
    let is_number = |text: &str| !text.is_empty() && text.bytes().all(|c| c.is_ascii_digit());
    let (rest, place) = text.rsplit_once(" at line ")?;
    let (line, column) = place.split_once(", column ")?;
    (is_number(line) && is_number(column)).then_some(rest)
}

/// Read YAML.
///
/// # Errors
/// When the text is not YAML, or not what `T` expects.
pub fn from_str<T: DeserializeOwned>(text: &str) -> Result<T, Error> {
    serde_saphyr::with_deserializer_from_str_with_options(text, read_options(), |reader| {
        read_erased(reader)
    })
    .map_err(|e| Error(message(&e)))
}

/// Read YAML, and tell `unknown` of each key that `T` has no use for.
///
/// # Errors
/// When the text is not YAML, or not what `T` expects.
pub fn from_str_telling<T: DeserializeOwned>(
    text: &str,
    mut unknown: impl FnMut(serde_ignored::Path<'_>),
) -> Result<T, Error> {
    serde_saphyr::with_deserializer_from_str_with_options(text, read_options(), |reader| {
        read_erased(serde_ignored::Deserializer::new(reader, &mut unknown))
    })
    .map_err(|e| Error(message(&e)))
}

/// Write YAML.
///
/// # Errors
/// When `value` fails to serialize.
pub fn to_string<T: Serialize>(value: &T) -> Result<String, Error> {
    let options = serde_saphyr::ser_options! {
        // Folding would break long URLs and tokens over lines.
        folded_wrap_chars: usize::MAX,
    };
    serde_saphyr::to_string_with_options(value, options).map_err(|e| Error(e.to_string()))
}

#[cfg(all(test, feature = "engine"))]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    #[test]
    fn scalars_are_what_they_look_like() {
        let value: Value = from_str(
            "on: yes\noff: true\nzip: 01234\nbig: 1_000\nhex: 0XFF\nn: 12\nf: 1.5\nnone: ~\nempty:\n",
        )
        .unwrap();
        assert_eq!(
            value,
            json!({
                "on": "yes", "off": true, "zip": "01234", "big": "1_000", "hex": "0XFF",
                "n": 12, "f": 1.5, "none": null, "empty": null
            })
        );
    }

    #[test]
    fn what_is_written_reads_back() {
        let value = json!({
            "yes": "no", "number": "12", "zip": "01234", "null": "null", "tilde": "~",
            "date": "2026-01-01", "time": "12:30", "lines": "a\n  b\n\nc\n", "space": " x ",
            "long": "word ".repeat(60), "tab": "a\tb", "colon": "a: b # c", "list": [], "map": {},
            "nested": [{ "a": [1, 2.5, -3, true, null] }], "quote": "'\"", "empty": "",
            "emoji": "\u{1f600}", "control": "\u{7}", "crlf": "a\r\nb",
        });
        let text = crate::config::json_yaml::to_yaml(&value).unwrap();
        assert_eq!(from_str::<Value>(&text).unwrap(), value, "{text}");
    }

    #[test]
    fn errors_name_the_line() {
        let error = from_str::<Value>("a: 1\nb: [\n").unwrap_err().to_string();
        assert!(error.contains("line "), "{error}");
        assert!(!error.contains('\n'), "{error}");
        let twice = from_str::<Value>("a: 1\nb: 2\na: 3\n")
            .unwrap_err()
            .to_string();
        assert!(twice.contains("line 3"), "{twice}");
    }

    #[test]
    fn large_files_load_and_bombs_do_not() {
        use std::fmt::Write as _;
        let mut large = String::new();
        for i in 0..120_000 {
            writeln!(large, "- {{ id: {i}, a: [1, 2, 3, 4, 5, 6, 7] }}").unwrap();
        }
        assert_eq!(from_str::<Vec<Value>>(&large).unwrap().len(), 120_000);

        assert!(from_str::<Value>(&"[".repeat(100_000)).is_err());
        let mut bomb = String::from("a0: &a0 [x, x, x, x, x, x, x, x, x, x]\n");
        for i in 1..12 {
            let previous = format!("*a{}, ", i - 1).repeat(10);
            writeln!(bomb, "a{i}: &a{i} [{previous}]").unwrap();
        }
        assert!(from_str::<Value>(&bomb).is_err());
    }
}
