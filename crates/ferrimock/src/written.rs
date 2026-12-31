//! The same words in a file and in code: `max_size` in one is `maxSize` in the
//! other, and neither takes a word that there is not.

/// `Name` as code has it: `max_size` is `maxSize`.
#[cfg(feature = "engine")]
fn camel(name: &str) -> String {
    let mut parts = name.split('_');
    let first = parts.next().unwrap_or_default().to_string();
    parts.fold(first, |mut written, part| {
        let mut rest = part.chars();
        written.extend(rest.next().map(|c| c.to_ascii_uppercase()));
        written + rest.as_str()
    })
}

/// The other way round than [`from_code`]: what a file has, for code to read.
#[cfg(feature = "engine")]
#[must_use]
pub fn to_code(
    value: serde_json::Value,
    within: &[&str],
) -> serde_json::Map<String, serde_json::Value> {
    let serde_json::Value::Object(fields) = value else {
        return serde_json::Map::new();
    };
    fields
        .into_iter()
        .map(|(name, held)| {
            let held = if within.contains(&name.as_str()) {
                to_code(held, &[]).into()
            } else {
                held
            };
            (camel(&name), held)
        })
        .collect()
}

/// Read options that code has written.
///
/// Their names are `camelCase` there and `snake_case` in a file. Only names of
/// ours are changed: those of `written` itself, and of the objects in it that
/// are called one of `within`.
pub fn from_code<T: serde::de::DeserializeOwned>(
    written: serde_json::Value,
    within: &[&str],
) -> crate::Result<T> {
    use serde_json::Value;

    fn snake(name: &str) -> String {
        let mut snake = String::with_capacity(name.len() + 4);
        for c in name.chars() {
            if c.is_ascii_uppercase() {
                snake.push('_');
            }
            snake.push(c.to_ascii_lowercase());
        }
        snake
    }

    fn renamed(fields: serde_json::Map<String, Value>, within: &[&str]) -> Value {
        let fields = fields.into_iter().map(|(name, held)| {
            let held = match held {
                Value::Object(inner) if within.contains(&name.as_str()) => renamed(inner, within),
                Value::Array(list) if within.contains(&name.as_str()) => list
                    .into_iter()
                    .map(|item| match item {
                        Value::Object(inner) => renamed(inner, within),
                        item => item,
                    })
                    .collect(),
                held => held,
            };
            (snake(&name), held)
        });
        fields.collect::<serde_json::Map<_, _>>().into()
    }

    let Value::Object(fields) = written else {
        return Err(crate::mp_err!("expected an object of options"));
    };
    let fields = renamed(fields, within);
    let mut unknown = None;
    let mut tell = |path: serde_ignored::Path<'_>| {
        unknown.get_or_insert_with(|| written_at(&path));
    };
    let read = crate::yaml::read_erased(serde_ignored::Deserializer::new(fields, &mut tell))?;
    match unknown {
        Some(name) => Err(crate::mp_err!("there is no option `{name}`")),
        None => Ok(read),
    }
}

/// Read YAML or JSON that is `what`, such as `a profile`. A key that there is
/// not is an error.
pub fn read_whole<T: serde::de::DeserializeOwned>(what: &str, text: &str) -> crate::Result<T> {
    let mut unknown = Vec::new();
    let read = crate::yaml::from_str_telling(text, |path| unknown.push(written_at(&path)))?;
    whole_of(what, read, &unknown)
}

/// Where a key is, as `mocks[0].response.body`.
pub fn written_at(path: &serde_ignored::Path<'_>) -> String {
    use serde_ignored::Path;
    match path {
        Path::Root => String::new(),
        Path::Seq { parent, index } => format!("{}[{index}]", written_at(parent)),
        Path::Map { parent, key } => match written_at(parent) {
            parent if parent.is_empty() => key.clone(),
            parent => format!("{parent}.{key}"),
        },
        Path::Some { parent }
        | Path::NewtypeStruct { parent }
        | Path::NewtypeVariant { parent } => written_at(parent),
    }
}

pub fn whole_of<T>(what: &str, read: T, unknown: &[String]) -> crate::Result<T> {
    if unknown.is_empty() {
        return Ok(read);
    }
    let unknown = unknown.iter().map(|path| format!("`{path}`"));
    let unknown = unknown.collect::<Vec<_>>().join(", ");
    Err(crate::mp_err!("{what} has no {unknown}"))
}
