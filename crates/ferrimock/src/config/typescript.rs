//! Mocks as the TypeScript that somebody would write for them.
//!
//! What `serve` and `world` say in a file, `serve()` and `world.define()` say in
//! code with the same words, and a plain answer is a handler. What no handler
//! can say as well, such as a file to answer with, is left over.

use std::fmt::Write as _;

use serde_json::{Map as JsonMap, Value as JsonValue, json};

use super::parser::{MockCollectionConfig, MockConfig, RecordsConfig, WorldConfig};
use super::{Body, duration::parse_duration, to_code};

/// Longer lines than this are broken.
const WIDTH: usize = 100;

#[derive(Debug, Clone, Default)]
pub struct Script {
    /// Names and contents.
    pub files: Vec<(String, String)>,
    /// Mocks that only a mock file can have.
    pub rest: Vec<MockConfig>,
}

/// Write `collection` as `records.ts`, `seed.json` and `handlers.ts`, by the
/// names that `named` gives them. `origin` is what a mock for a host is of.
pub fn write(
    collection: MockCollectionConfig,
    origin: Option<&str>,
    named: impl Fn(&str) -> String,
) -> Script {
    let mut script = Script::default();
    let mut types: Vec<String> = Vec::new();
    if let Some(world) = collection.world {
        types.extend(world.types.keys().cloned());
        let seed = named("seed.json");
        let (text, records) = world_of(world, &seed);
        script.files.push((named("records.ts"), text));
        if let Some(records) = records {
            script.files.push((seed, records));
        }
    }

    let mut mocks = collection.mocks;
    // The first that fits answers, where a file has numbers for that.
    mocks.sort_by_key(|mock| (mock.serve.is_none(), std::cmp::Reverse(mock.priority)));
    let mut handlers = Vec::new();
    let mut used = Used::default();
    for mock in mocks {
        let written = match &mock.serve {
            Some(_) => served(&mock, &types, &mut used),
            None => handler(&mock, origin, &mut used),
        };
        match written {
            Some(text) => handlers.push(text),
            None => script.rest.push(mock),
        }
    }
    if !handlers.is_empty() {
        let records = named("records.ts");
        let text = used.around(&handlers, &records);
        script.files.push((named("handlers.ts"), text));
    }
    script
}

/// What a script needs besides its handlers.
#[derive(Default)]
struct Used {
    http: bool,
    response: bool,
    serve: bool,
    delay: bool,
    query: bool,
    types: std::collections::BTreeSet<String>,
}

impl Used {
    fn around(&self, handlers: &[String], records: &str) -> String {
        let names = [
            (self.delay, "delay"),
            (self.http, "http"),
            (self.response, "HttpResponse"),
            (self.serve, "serve"),
        ];
        let names = names.iter().filter(|(is_used, _)| *is_used);
        let names = names.map(|(_, name)| *name).collect::<Vec<_>>().join(", ");
        let mut text = format!("import {{ {names} }} from \"ferrimock\";\n");
        if !self.types.is_empty() {
            let types = self.types.iter().cloned().collect::<Vec<_>>().join(", ");
            let from = records.trim_end_matches(".ts");
            let _ = writeln!(text, "import {{ {types} }} from \"./{from}.js\";");
        }
        if self.query {
            text += "\n/** Whether the query of a request has these. */\n\
                     const asks = (request: Request, wanted: Record<string, string>) => {\n  \
                     const query = new URL(request.url).searchParams;\n  \
                     return Object.entries(wanted).every(([name, value]) => query.get(name) === value);\n\
                     };\n";
        }
        text += "\nexport const handlers = [\n";
        for handler in handlers {
            let _ = writeln!(text, "  {},", handler.replace('\n', "\n  "));
        }
        text + "];\n"
    }
}

fn world_of(mut world: WorldConfig, seed: &str) -> (String, Option<String>) {
    let records = match world.records.take() {
        Some(RecordsConfig::Inline(records)) if !records.is_empty() => Some(records),
        _ => None,
    };
    let names = world.types.keys().cloned().collect::<Vec<_>>().join(", ");
    let block = serde_json::to_value(&world).unwrap_or_default();
    let mut block = to_code(block, &[]);
    let mut text = String::from("import { world } from \"ferrimock\";\n");
    // First what there is, and then what is in it and how it behaves.
    let mut fields = Vec::new();
    for name in ["types", "relations"] {
        fields.extend(block.remove(name).map(|held| (name.to_string(), held)));
    }
    if records.is_some() {
        let _ = writeln!(
            text,
            "import records from \"./{seed}\" with {{ type: \"json\" }};"
        );
        fields.push(("records".into(), JsonValue::Null));
    }
    fields.extend(block);
    let _ = writeln!(text, "\nexport const {{ {names} }} = world.define({{");
    for (name, held) in fields {
        if name == "records" {
            text += "  records,\n";
        } else {
            let _ = writeln!(text, "  {name}: {},", literal(&held, 1, name.len() + 5));
        }
    }
    text += "});\n";
    let records = records.map(|held| {
        let held = held.into_iter().map(|(name, held)| {
            let held = held.into_iter().map(JsonValue::Object).collect();
            (name, JsonValue::Array(held))
        });
        self::records(&held.collect())
    });
    (text, records)
}

/// Records by type as JSON, with a line for each, so that a change shows as one.
#[must_use]
pub fn records(records: &JsonMap<String, JsonValue>) -> String {
    let types = records.iter().map(|(name, held)| {
        let held = held.as_array().into_iter().flatten();
        let held = held.map(|record| format!("\n    {record}"));
        let held = held.collect::<Vec<_>>().join(",");
        let close = if held.is_empty() { "" } else { "\n  " };
        format!("  {}: [{held}{close}]", json!(name))
    });
    format!("{{\n{}\n}}\n", types.collect::<Vec<_>>().join(",\n"))
}

fn served(mock: &MockConfig, types: &[String], used: &mut Used) -> Option<String> {
    let what = mock.serve.as_ref()?.what.clone();
    let options = serde_json::to_value(mock).ok()?;
    let mut options = to_code(options, &["behaviour", "uploads"]);
    options.remove("id");
    options.remove("serve");
    let of = if types.contains(&what) {
        used.types.insert(what.clone());
        what
    } else {
        json!(what).to_string()
    };
    used.serve = true;
    // Where it is comes first, whatever else there is to say.
    let mut ordered = JsonMap::new();
    for name in [
        "at", "record", "by", "only", "list", "get", "create", "update", "replace",
    ] {
        ordered.extend(options.remove(name).map(|held| (name.to_string(), held)));
    }
    ordered.extend(options);
    let start = format!("...serve({of}, ");
    let options = literal(&ordered.into(), 0, start.len() + 4);
    Some(format!("{start}{options})"))
}

/// A pattern as `http.get()` takes it.
fn path_of(url: &str) -> Option<(String, Vec<(String, String)>)> {
    let (path, is_exact) = match url.strip_prefix("exact:") {
        Some(path) => (path, true),
        None => (url, false),
    };
    let (path, query) = path.split_once('?').unwrap_or((path, ""));
    let is_plain = |part: &str| {
        let part = if is_exact {
            part
        } else {
            part.strip_prefix(':').unwrap_or(part)
        };
        !part.contains([':', '*', '(', ')', '+', '~', '\\', '^', '$', '|', '{', '}'])
    };
    if !path.starts_with('/') || !path.split('/').all(is_plain) {
        return None;
    }
    let query = form_urlencoded::parse(query.as_bytes());
    Some((path.to_string(), query.into_owned().collect()))
}

/// A condition on a field of the body: `$.filter.name` is `"a"`.
fn condition(path: &str, wanted: &JsonValue) -> Option<String> {
    if wanted.is_array() || wanted.is_object() {
        return None;
    }
    if let Some(text) = path.strip_prefix('@') {
        return Some(format!(
            "(await request.clone().text()) !== {}",
            json!(text)
        ));
    }
    let mut place = String::from("(await request.clone().json())");
    for part in path.strip_prefix("$.")?.split('.') {
        let is_name = part.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
        if !is_name || part.starts_with(|c: char| c.is_ascii_digit()) {
            return None;
        }
        let _ = write!(place, "?.{part}");
    }
    Some(format!("{place} !== {wanted}"))
}

fn handler(mock: &MockConfig, origin: Option<&str>, used: &mut Used) -> Option<String> {
    let has_more = mock.request.is_some()
        || mock.patch.is_some()
        || mock.machine.is_some()
        || mock.responses.is_some()
        || mock.refused.is_some()
        || mock.chaos.is_some()
        || mock.scope.is_some()
        || mock.vars.is_some()
        || !mock.enabled
        || mock.times.is_some_and(|times| times != 1);
    let asked = mock.match_config.as_ref()?;
    let ([method], [url]) = (asked.methods.as_slice(), asked.urls.as_slice()) else {
        return None;
    };
    let method = method.to_ascii_lowercase();
    let is_known =
        ["get", "post", "put", "patch", "delete", "head", "options"].contains(&method.as_str());
    let is_plain = asked.headers.is_empty()
        && asked.graphql.is_none()
        && asked.mcp.is_none()
        && asked.ai.is_none();
    if has_more || !is_known || !is_plain {
        return None;
    }
    let (path, mut query) = path_of(url)?;
    for (name, value) in &asked.query {
        if value.starts_with('~') || value == "?" || value == "!" {
            return None;
        }
        query.push((name.clone(), value.clone()));
    }
    query.sort();
    query.dedup();
    let at = match &asked.host {
        Some(host) if host.contains(['*', '~', '^']) => return None,
        Some(host) => match origin.filter(|origin| origin.ends_with(host.as_str())) {
            Some(origin) => format!("{origin}{path}"),
            None => format!("https://{host}{path}"),
        },
        None => path,
    };

    let mut before = Vec::new();
    if !query.is_empty() {
        let names = query.into_iter().map(|(name, value)| (name, value.into()));
        let wanted = literal(&names.collect::<JsonMap<_, _>>().into(), 1, 30);
        before.push(format!("if (!asks(request, {wanted})) return;"));
    }
    let mut conditions = asked
        .body
        .iter()
        .map(|(path, wanted)| condition(path, wanted))
        .collect::<Option<Vec<_>>>()?;
    conditions.sort();
    before.extend(conditions.iter().map(|held| format!("if ({held}) return;")));
    let reads = !before.is_empty();
    if let Some(delay) = &mock.delay {
        let millis = parse_duration(delay).ok()?.as_millis();
        before.push(format!("await delay({millis});"));
    }
    let answer = answer_of(mock)?;

    used.query |= before.iter().any(|line| line.contains("asks("));
    used.delay |= mock.delay.is_some();
    used.http = true;
    used.response = true;
    let options = if mock.times.is_some() {
        ", { once: true }"
    } else {
        ""
    };
    let at = json!(at);
    let text = if before.is_empty() {
        format!("http.{method}({at}, () => {answer}{options})")
    } else {
        let is_async = before.iter().any(|line| line.contains("await "));
        let is_async = if is_async { "async " } else { "" };
        let given = if reads { "({ request })" } else { "()" };
        let before = before.join("\n  ");
        let answer = answer.replace('\n', "\n  ");
        format!(
            "http.{method}({at}, {is_async}{given} => {{\n  {before}\n  return {answer};\n}}{options})"
        )
    };
    Some(match &mock.description {
        Some(said) => format!("// {}\n{text}", said.replace('\n', "\n// ")),
        None => text,
    })
}

/// `HttpResponse.json(…)`, or what else is answered.
fn answer_of(mock: &MockConfig) -> Option<String> {
    let response = mock.response_config.as_ref()?;
    let mut headers: Vec<(String, String)> = response
        .headers
        .iter()
        .map(|(name, value)| (name.to_ascii_lowercase(), value.clone()))
        .collect();
    headers.sort();
    if headers.iter().any(|(_, value)| value.contains('\n')) {
        return None;
    }
    let has_json = |headers: &[(String, String)]| {
        let mut kinds = headers.iter().filter(|(name, _)| name == "content-type");
        kinds.next().is_some_and(|(_, kind)| kind.contains("json"))
    };
    let body = match &response.body {
        Body::Json(value) => Some(value.clone()),
        Body::Text(text) if has_json(&headers) => serde_json::from_str(text).ok(),
        _ => None,
    };
    let (start, body) = match (body, &response.body) {
        (Some(body), _) => {
            headers.retain(|(name, value)| name != "content-type" || value != "application/json");
            ("HttpResponse.json(", literal(&body, 0, 40))
        }
        (None, Body::Text(text)) if !text.is_empty() => {
            ("new HttpResponse(", json!(text).to_string())
        }
        (None, Body::Text(_) | Body::Unsaid) => ("new HttpResponse(", "null".to_string()),
        _ => return None,
    };
    let mut options = JsonMap::new();
    if let Some(status) = response.status.filter(|status| *status != 200) {
        options.insert("status".into(), status.into());
    }
    if !headers.is_empty() {
        let headers = headers
            .into_iter()
            .map(|(name, value)| (name, value.into()));
        options.insert("headers".into(), headers.collect::<JsonMap<_, _>>().into());
    }
    if options.is_empty() {
        return Some(format!("{start}{body})"));
    }
    Some(format!(
        "{start}{body}, {})",
        literal(&options.into(), 0, 40)
    ))
}

fn is_name(text: &str) -> bool {
    let is_first = |c: char| c.is_ascii_alphabetic() || c == '_' || c == '$';
    text.starts_with(is_first) && text.chars().all(|c| is_first(c) || c.is_ascii_digit())
}

/// A value as code, on one line where there is room for it after `before`
/// characters, and else with a line for each of what is in it.
fn literal(value: &JsonValue, depth: usize, before: usize) -> String {
    let line = one_line(value);
    if depth * 2 + before + line.len() <= WIDTH {
        return line;
    }
    let (inner, outer) = ("  ".repeat(depth + 1), "  ".repeat(depth));
    match value {
        JsonValue::Object(fields) if !fields.is_empty() => {
            let fields = fields.iter().map(|(name, held)| {
                let name = field_name(name);
                let held = literal(held, depth + 1, name.len() + 3);
                format!("{inner}{name}: {held},\n")
            });
            format!("{{\n{}{outer}}}", fields.collect::<String>())
        }
        JsonValue::Array(items) if !items.is_empty() => {
            let items = items
                .iter()
                .map(|item| format!("{inner}{},\n", literal(item, depth + 1, 1)));
            format!("[\n{}{outer}]", items.collect::<String>())
        }
        _ => line,
    }
}

fn field_name(name: &str) -> String {
    let is_index = |text: &str| {
        text == "0" || !text.starts_with('0') && text.bytes().all(|byte| byte.is_ascii_digit())
    };
    if is_name(name) || !name.is_empty() && is_index(name) {
        name.to_string()
    } else {
        json!(name).to_string()
    }
}

fn one_line(value: &JsonValue) -> String {
    match value {
        JsonValue::Object(fields) if !fields.is_empty() => {
            let fields = fields
                .iter()
                .map(|(name, held)| format!("{}: {}", field_name(name), one_line(held)));
            format!("{{ {} }}", fields.collect::<Vec<_>>().join(", "))
        }
        JsonValue::Array(items) => {
            let items = items.iter().map(one_line).collect::<Vec<_>>();
            format!("[{}]", items.join(", "))
        }
        other => other.to_string(),
    }
}
