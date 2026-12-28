//! What a form brings: its fields, and its files.
//!
//! A body is looked through once and nothing of it is copied: a part is a slice
//! of it. The same reading serves `match.form` and `match.files`, and the `form`
//! and `files` of a template, so that what a mock matched is what it answers with.

use std::borrow::Cow;

use memchr::memmem;
use serde_json::{Map, Value, json};

/// A part of a form.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Part<'a> {
    /// What the field is called.
    pub field: Cow<'a, str>,
    /// The name of the file, for a part that is one.
    pub name: Option<Cow<'a, str>>,
    pub media: Option<&'a str>,
    pub content: &'a [u8],
}

/// Text of a file that a template gets with it. More belongs in no answer.
const MOST_TEXT: usize = 64 * 1024;
/// More parts than any form has, and few enough to look through.
const MOST_PARTS: usize = 10_000;

/// The parts of a form, or `None` for a body that is none.
///
/// The body says itself what it is: one of several parts begins with the line
/// that is between them.
#[must_use]
pub fn parts(body: &[u8]) -> Option<Vec<Part<'_>>> {
    if body.starts_with(b"--") {
        multipart(body)
    } else {
        urlencoded(body)
    }
}

fn multipart(body: &[u8]) -> Option<Vec<Part<'_>>> {
    let end = memchr::memchr(b'\n', body)?;
    let line = body.get(..end)?.trim_ascii_end();
    // `--` and the boundary, which has 70 characters at most.
    if !(3..=74).contains(&line.len()) {
        return None;
    }
    let mut mark = b"\r\n".to_vec();
    mark.extend(line);
    let finder = memmem::Finder::new(&mark);

    let mut out = Vec::new();
    let mut rest = body.get(end + 1..)?;
    while out.len() < MOST_PARTS {
        // A file may have the mark in it as the start of some longer line.
        let (stop, after) = finder.find_iter(rest).find_map(|stop| {
            let after = rest.get(stop + mark.len()..)?;
            let is_mark = after.starts_with(b"--") || after.trim_ascii_start().len() < after.len();
            is_mark.then_some((stop, after))
        })?;
        out.extend(part(rest.get(..stop)?));
        if after.starts_with(b"--") {
            return Some(out);
        }
        rest = after.get(memchr::memchr(b'\n', after)? + 1..)?;
    }
    Some(out)
}

fn part(raw: &[u8]) -> Option<Part<'_>> {
    let (head, content) = if let Some(content) = raw.strip_prefix(b"\r\n") {
        (&b""[..], content)
    } else {
        let gap = memmem::find(raw, b"\r\n\r\n")?;
        (raw.get(..gap)?, raw.get(gap + 4..)?)
    };
    let mut out = Part {
        field: Cow::Borrowed(""),
        name: None,
        media: None,
        content,
    };
    for line in std::str::from_utf8(head).ok()?.split("\r\n") {
        let Some((header, value)) = line.split_once(':') else {
            continue;
        };
        if header.eq_ignore_ascii_case("content-type") {
            out.media = Some(value.trim());
        } else if header.eq_ignore_ascii_case("content-disposition") {
            out.field = parameter(value, "name").unwrap_or_default();
            // The one with an encoding is the exact one, where there are both.
            out.name = parameter(value, "filename*")
                .and_then(|name| {
                    let name = name.rsplit_once("''").map_or(&*name, |(_, name)| name);
                    Some(Cow::Owned(urlencoding::decode(name).ok()?.into_owned()))
                })
                .or_else(|| parameter(value, "filename"));
        }
    }
    Some(out)
}

/// `form-data; name="a b"; filename="c;d.txt"`: the value of one of them.
fn parameter<'a>(header: &'a str, wanted: &str) -> Option<Cow<'a, str>> {
    let mut rest = header.split_once(';')?.1;
    loop {
        let (name, after) = rest.split_once('=')?;
        let after = after.trim_start();
        let (value, next) = if let Some(quoted) = after.strip_prefix('"') {
            let end = quoted.find('"')?;
            (quoted.get(..end)?, quoted.get(end + 1..)?)
        } else {
            let end = after.find(';').unwrap_or(after.len());
            (after.get(..end)?.trim_end(), after.get(end..)?)
        };
        if name.trim().eq_ignore_ascii_case(wanted) {
            // Browsers write a quote and the ends of lines like this, and no more.
            return Some(if value.contains('%') && !wanted.ends_with('*') {
                let value = value.replace("%22", "\"").replace("%0D", "\r");
                Cow::Owned(value.replace("%0A", "\n"))
            } else {
                Cow::Borrowed(value)
            });
        }
        rest = next.trim_start().strip_prefix(';')?;
    }
}

fn urlencoded(body: &[u8]) -> Option<Vec<Part<'_>>> {
    let text = std::str::from_utf8(body).ok()?;
    let is_form = text.contains('=') && !text.contains(['{', '<', ' ', '\n']);
    is_form.then(|| {
        text.split('&')
            .filter(|pair| !pair.is_empty())
            .take(MOST_PARTS)
            .map(|pair| {
                let (field, value) = pair.split_once('=').unwrap_or((pair, ""));
                Part {
                    field: crate::types::decode_query_part(field),
                    name: None,
                    media: None,
                    // Its value is encoded still, which `value` undoes.
                    content: value.as_bytes(),
                }
            })
            .collect()
    })
}

/// The text of a field.
fn value<'a>(part: &Part<'a>, is_encoded: bool) -> Option<Cow<'a, str>> {
    let text = std::str::from_utf8(part.content).ok()?;
    Some(if is_encoded {
        crate::types::decode_query_part(text)
    } else {
        Cow::Borrowed(text)
    })
}

/// `form` and `files` as a template has them. A field that is there twice is a list.
#[must_use]
pub fn for_template(body: &[u8]) -> (Value, Value) {
    let is_encoded = !body.starts_with(b"--");
    let mut form = Map::new();
    let mut files = Vec::new();
    for part in parts(body).unwrap_or_default() {
        if let Some(name) = &part.name {
            // An input without a file sends a part that has no name and no bytes.
            if name.is_empty() && part.content.is_empty() {
                continue;
            }
            let text = (part.content.len() <= MOST_TEXT)
                .then(|| std::str::from_utf8(part.content).ok())
                .flatten();
            files.push(json!({
                "field": part.field, "name": name, "size": part.content.len(),
                "type": part.media.unwrap_or("application/octet-stream"), "text": text,
            }));
            continue;
        }
        let value = Value::from(value(&part, is_encoded).unwrap_or_default());
        match form.get_mut(&*part.field) {
            Some(Value::Array(held)) => held.push(value),
            Some(held) => *held = json!([held.take(), value]),
            None => {
                form.insert(part.field.into_owned(), value);
            }
        }
    }
    (form.into(), files.into())
}

/// Text that is as said, matches `~regex`, or is there at all for `*`.
#[derive(Debug, Clone)]
pub enum Wanted {
    Any,
    Exact(String),
    Regex(regex::Regex),
}

impl Wanted {
    fn new(text: &str) -> crate::Result<Self> {
        Ok(match text.strip_prefix('~') {
            _ if text == "*" => Self::Any,
            Some(regex) => Self::Regex(
                regex::Regex::new(regex)
                    .map_err(|e| crate::mp_err!("invalid regex {regex:?}: {e}"))?,
            ),
            None => Self::Exact(text.to_string()),
        })
    }

    fn fits(&self, text: &str) -> bool {
        match self {
            Self::Any => true,
            Self::Exact(wanted) => wanted == text,
            Self::Regex(regex) => regex.is_match(text),
        }
    }
}

/// A file that a mock is for.
#[derive(Debug, Clone)]
struct WantedFile {
    field: Wanted,
    name: Wanted,
    /// `image/png`, or `image/*`.
    media: Option<String>,
    least: usize,
    most: usize,
}

/// `match.form` and `match.files`: every one of them has to be in the form.
#[derive(Debug, Clone, Default)]
pub struct FormMatcher {
    fields: Vec<(String, Wanted)>,
    files: Vec<WantedFile>,
}

impl FormMatcher {
    /// Read `{ note: hi, code: "~^A" }`.
    pub fn with_fields(mut self, fields: &Value) -> crate::Result<Self> {
        for (field, wanted) in entries(fields, "form")? {
            let wanted = match wanted {
                Value::String(text) => Wanted::new(text)?,
                Value::Bool(true) => Wanted::Any,
                Value::Number(_) | Value::Bool(_) => Wanted::Exact(wanted.to_string()),
                _ => crate::mp_bail!("`form.{field}` has to be text, `~regex` or `*`"),
            };
            self.fields.push((field.clone(), wanted));
        }
        Ok(self)
    }

    /// Read `{ avatar: { type: "image/*", min_size: 5MB } }`.
    pub fn with_files(mut self, files: &Value) -> crate::Result<Self> {
        for (field, wanted) in entries(files, "files")? {
            let mut file = WantedFile {
                field: Wanted::new(field)?,
                name: Wanted::Any,
                media: None,
                least: 0,
                most: usize::MAX,
            };
            let limits = match wanted {
                Value::Bool(true) => Map::new(),
                Value::String(text) if text == "*" => Map::new(),
                Value::Object(limits) => limits.clone(),
                _ => crate::mp_bail!(
                    "`files.{field}` has `name`, `type`, `min_size` and `max_size`, or is `*`"
                ),
            };
            for (limit, value) in &limits {
                let text = || {
                    let text = value.as_str();
                    text.ok_or_else(|| crate::mp_err!("`files.{field}.{limit}` has to be text"))
                };
                match limit.as_str() {
                    "name" => file.name = Wanted::new(text()?)?,
                    "type" => file.media = Some(text()?.to_ascii_lowercase()),
                    "min_size" => file.least = size(value)?,
                    "max_size" => file.most = size(value)?,
                    other => crate::mp_bail!(
                        "`files.{field}` has no `{other}`: there is `name`, `type`, `min_size` \
                         and `max_size`"
                    ),
                }
            }
            self.files.push(file);
        }
        Ok(self)
    }

    /// What two mocks ask for together. `None` where they want one field to be
    /// different things, which no form that is made by a page has.
    #[must_use]
    pub fn and(&self, other: &Self) -> Option<Self> {
        let mut both = self.clone();
        for (field, wanted) in &other.fields {
            let held = both.fields.iter().find(|(name, _)| name == field);
            if let Some((_, Wanted::Exact(held))) = held
                && !wanted.fits(held)
            {
                return None;
            }
            both.fields.push((field.clone(), wanted.clone()));
        }
        both.files.extend(other.files.iter().cloned());
        Some(both)
    }

    /// A form that has all of it, with its `content-type`. `text_for` finds what
    /// a regular expression matches.
    ///
    /// `None` where there is none, or only one of more than 16 MB.
    #[must_use]
    pub fn example(
        &self,
        text_for: impl Fn(&regex::Regex) -> Option<String>,
    ) -> Option<(&'static str, String)> {
        use std::fmt::Write as _;

        const BOUNDARY: &str = "ferrimock";
        const MOST: usize = 16_000_000;
        let some = |wanted: &Wanted, any: &str| match wanted {
            Wanted::Any => Some(any.to_string()),
            Wanted::Exact(text) => Some(text.clone()),
            Wanted::Regex(regex) => text_for(regex),
        };
        // What says exactly what a field is says it for the others too.
        let mut fields: Vec<(&str, String)> = Vec::new();
        for (field, wanted) in &self.fields {
            if !matches!(wanted, Wanted::Exact(_)) && fields.iter().any(|(name, _)| name == field) {
                continue;
            }
            fields.push((field, some(wanted, "a")?));
        }
        let mut body = String::new();
        for (field, value) in fields {
            let _ = write!(
                body,
                "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"{field}\"\r\n\r\n{value}\r\n"
            );
        }
        for file in &self.files {
            let size = file.least.max(usize::from(file.most > 0));
            if size > MOST || size > file.most {
                return None;
            }
            let field = some(&file.field, "file")?;
            let name = some(&file.name, "a")?;
            let media = file.media.as_deref().unwrap_or("text/plain");
            let media = media.replace("/*", "/x");
            let _ = write!(
                body,
                "--{BOUNDARY}\r\nContent-Disposition: form-data; name=\"{field}\"; \
                 filename=\"{name}\"\r\nContent-Type: {media}\r\n\r\n{}\r\n",
                "a".repeat(size)
            );
        }
        let _ = write!(body, "--{BOUNDARY}--\r\n");
        self.matches(body.as_bytes())
            .then_some(("multipart/form-data; boundary=ferrimock", body))
    }

    #[must_use]
    pub fn matches(&self, body: &[u8]) -> bool {
        let is_encoded = !body.starts_with(b"--");
        let Some(parts) = parts(body) else {
            return false;
        };
        let has_field = |(field, wanted): &(String, Wanted)| {
            parts
                .iter()
                .filter(|part| part.name.is_none() && part.field == *field)
                .any(|part| value(part, is_encoded).is_some_and(|text| wanted.fits(&text)))
        };
        let has_file = |wanted: &WantedFile| {
            parts.iter().any(|part| {
                let Some(name) = &part.name else {
                    return false;
                };
                wanted.field.fits(&part.field)
                    && wanted.name.fits(name)
                    && (wanted.least..=wanted.most).contains(&part.content.len())
                    && !(name.is_empty() && part.content.is_empty())
                    && wanted
                        .media
                        .as_deref()
                        .is_none_or(|media| is_media(media, part.media.unwrap_or_default()))
            })
        };
        self.fields.iter().all(has_field) && self.files.iter().all(has_file)
    }
}

/// As it is said to somebody whose request does not fit.
impl std::fmt::Display for FormMatcher {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let show = |wanted: &Wanted| match wanted {
            Wanted::Any => "*".to_string(),
            Wanted::Exact(text) => format!("{text:?}"),
            Wanted::Regex(regex) => format!("~{regex}"),
        };
        f.write_str("a form with ")?;
        let mut before = "";
        for (field, wanted) in &self.fields {
            write!(f, "{before}{field} = {}", show(wanted))?;
            before = ", ";
        }
        for file in &self.files {
            write!(f, "{before}file {}", show(&file.field))?;
            if !matches!(file.name, Wanted::Any) {
                write!(f, " named {}", show(&file.name))?;
            }
            if let Some(media) = &file.media {
                write!(f, " of {media}")?;
            }
            if file.least > 0 {
                write!(f, " from {} bytes", file.least)?;
            }
            if file.most < usize::MAX {
                write!(f, " up to {} bytes", file.most)?;
            }
            before = ", ";
        }
        Ok(())
    }
}

fn entries<'v>(value: &'v Value, name: &str) -> crate::Result<&'v Map<String, Value>> {
    value
        .as_object()
        .filter(|held| !held.is_empty())
        .ok_or_else(|| crate::mp_err!("`{name}` has the fields of a form, by their names"))
}

fn is_media(wanted: &str, given: &str) -> bool {
    let given = given.split(';').next().unwrap_or_default().trim();
    let given = given.to_ascii_lowercase();
    match wanted.strip_suffix("/*") {
        Some(kind) => given.split('/').next() == Some(kind),
        None => given == wanted,
    }
}

/// `5MB`, `10KiB`, or bytes.
pub fn size(value: &Value) -> crate::Result<usize> {
    let text = match value {
        Value::Number(number) => number.to_string(),
        Value::String(text) => text.trim().to_string(),
        _ => String::new(),
    };
    let at = text
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(text.len());
    let (number, unit) = text.split_at(at);
    let unit = match unit.trim().to_ascii_lowercase().as_str() {
        "" | "b" => Some(1),
        "k" | "kb" => Some(1000),
        "m" | "mb" => Some(1_000_000),
        "g" | "gb" => Some(1_000_000_000),
        "kib" => Some(1 << 10),
        "mib" => Some(1 << 20),
        "gib" => Some(1 << 30),
        _ => None,
    };
    let number = number.parse::<usize>().ok();
    number
        .zip(unit)
        .and_then(|(number, unit)| number.checked_mul(unit))
        .ok_or_else(|| crate::mp_err!("{value} is no size, such as `5MB`, `10KiB` or `2048`"))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    const FORM: &[u8] =
        b"--X\r\nContent-Disposition: form-data; name=\"note\"\r\n\r\nh\xc3\xa9!\r\n\
        --X\r\nContent-Disposition: form-data; name=\"tag\"\r\n\r\na\r\n\
        --X\r\nContent-Disposition: form-data; name=\"tag\"\r\n\r\nb\r\n\
        --X\r\ncontent-disposition: form-data; name=\"pic\"; filename=\"a;%22b%22.png\"\r\n\
        Content-Type: image/png\r\n\r\n\x89PNG\r\n--Y\r\n\r\n\
        --X\r\nContent-Disposition: form-data; name=\"none\"; filename=\"\"\r\n\r\n\r\n--X--\r\n";

    fn matcher(form: &Value, files: &Value) -> FormMatcher {
        let mut matcher = FormMatcher::default();
        if !form.is_null() {
            matcher = matcher.with_fields(form).unwrap();
        }
        if !files.is_null() {
            matcher = matcher.with_files(files).unwrap();
        }
        matcher
    }

    #[test]
    fn a_form_is_read_as_a_browser_writes_it() {
        let (form, files) = for_template(FORM);
        assert_eq!(form, json!({ "note": "hé!", "tag": ["a", "b"] }));
        assert_eq!(
            files,
            json!([{
                "field": "pic", "name": "a;\"b\".png", "type": "image/png", "size": 11, "text": null,
            }])
        );
        let (form, files) = for_template(b"a=1+2&b=%C3%A9&a=3&c");
        assert_eq!(form, json!({ "a": ["1 2", "3"], "b": "é", "c": "" }));
        assert_eq!(files, json!([]));
        for other in [
            &b"{\"a\": \"b=c\"}"[..],
            b"plain",
            b"",
            b"--",
            b"--X\r\nbroken",
        ] {
            assert_eq!(for_template(other), (json!({}), json!([])));
        }
    }

    #[test]
    fn a_mock_is_for_the_forms_that_have_all_it_names() {
        let null = Value::Null;
        for (form, files, fits) in [
            (json!({ "note": "hé!" }), null.clone(), true),
            (json!({ "note": "~^h", "tag": "b" }), null.clone(), true),
            (json!({ "note": "*", "pic": "*" }), null.clone(), false),
            (null.clone(), json!({ "pic": true }), true),
            (null.clone(), json!({ "*": { "type": "image/*" } }), true),
            (
                null.clone(),
                json!({ "pic": { "type": "image/jpeg" } }),
                false,
            ),
            (
                null.clone(),
                json!({ "pic": { "name": "~\\.png$", "max_size": 11 } }),
                true,
            ),
            (null.clone(), json!({ "pic": { "max_size": 10 } }), false),
            (null.clone(), json!({ "pic": { "min_size": "1kB" } }), false),
            // Nobody chose a file for that one.
            (null.clone(), json!({ "none": true }), false),
        ] {
            assert_eq!(matcher(&form, &files).matches(FORM), fits, "{form} {files}");
        }
        assert!(!matcher(&json!({ "a": "*" }), &null).matches(b"{}"));
        for wrong in [
            json!({ "pic": { "maxsize": 3 } }),
            json!({ "pic": { "max_size": "big" } }),
        ] {
            assert!(
                FormMatcher::default().with_files(&wrong).is_err(),
                "{wrong}"
            );
        }
    }

    proptest! {
        #[test]
        fn what_is_sent_is_what_is_read(
            held in prop::collection::vec(("[a-z]{1,8}", prop::option::of("[a-z ;.]{1,12}"), prop::collection::vec(any::<u8>(), 0..200)), 0..8)
        ) {
            let mut body = Vec::new();
            for (field, name, content) in &held {
                body.extend(b"--bo-un.dary\r\nContent-Disposition: form-data; name=\"");
                body.extend(field.as_bytes());
                if let Some(name) = name {
                    body.extend(b"\"; filename=\"");
                    body.extend(name.as_bytes());
                }
                body.extend(b"\"\r\n\r\n");
                body.extend(content);
                body.extend(b"\r\n");
            }
            body.extend(b"--bo-un.dary--\r\n");
            let read = parts(&body).unwrap_or_default();
            prop_assert_eq!(read.len(), held.len());
            for (part, (field, name, content)) in read.iter().zip(&held) {
                prop_assert_eq!(&part.field, field);
                prop_assert_eq!(part.name.as_deref(), name.as_deref());
                prop_assert_eq!(part.content, &content[..]);
            }
        }

        #[test]
        fn no_body_is_too_strange(body in prop::collection::vec(any::<u8>(), 0..300)) {
            let _ = for_template(&body);
            let _ = for_template(&[b"--a\r\n", &body[..], b"\r\n--a--"].concat());
        }
    }
}
