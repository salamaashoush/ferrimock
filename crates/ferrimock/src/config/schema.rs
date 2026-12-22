//! The mock format as a JSON Schema: what editors complete from, and what a
//! misspelled key is found with.
//!
//! Loading ignores keys it does not know, because a file may be written for a
//! newer version. A check must not: `delai: 2s` answers at once and says
//! nothing.

use crate::core::levenshtein_distance;
use serde_json::{Map, Value};
use std::collections::BTreeSet;
use std::sync::OnceLock;

/// Where the schema of the latest release is published.
pub const SCHEMA_URL: &str = "https://salamaashoush.github.io/ferrimock/mock.schema.json";

/// Other names of a key, which `serde` takes and the derived schema leaves out:
/// type, key, other name.
#[rustfmt::skip]
const ALIASES: &[(&str, &str, &str)] = &[
    ("AiResponseConfig", "strict_state", "strict"),
    ("AiUsageConfig", "completion_tokens", "output_tokens"),
    ("AiUsageConfig", "prompt_tokens", "input_tokens"),
    ("AiUsageConfig", "reasoning_tokens", "thoughts_tokens"),
    ("McpElicitationConfig", "requested_schema", "requestedSchema"),
    ("McpElicitationConfig", "requested_schema", "schema"),
    ("McpResourceConfig", "mime_type", "mimeType"),
    ("McpResourceTemplateConfig", "mime_type", "mimeType"),
    ("McpResourceTemplateConfig", "uri_template", "uriTemplate"),
    ("McpResponseConfig", "input_schema", "inputSchema"),
    ("McpResponseConfig", "is_error", "isError"),
    ("McpResponseConfig", "mime_type", "mimeType"),
    ("McpResponseConfig", "output_schema", "outputSchema"),
    ("McpResponseConfig", "progress", "progress_steps"),
    ("McpResponseConfig", "raw_result", "rawResult"),
    ("McpResponseConfig", "resource_blob", "resourceBlob"),
    ("McpResponseConfig", "resource_text", "resourceText"),
    ("McpResponseConfig", "structured_content", "structuredContent"),
    ("McpResponseConfig", "text", "result"),
    ("McpSamplingConfig", "max_tokens", "maxTokens"),
    ("McpSamplingConfig", "system_prompt", "systemPrompt"),
    ("McpToolAnnotationsConfig", "destructive_hint", "destructiveHint"),
    ("McpToolAnnotationsConfig", "idempotent_hint", "idempotentHint"),
    ("McpToolAnnotationsConfig", "open_world_hint", "openWorldHint"),
    ("McpToolAnnotationsConfig", "read_only_hint", "readOnlyHint"),
    ("McpToolConfig", "input_schema", "inputSchema"),
    ("McpToolConfig", "is_error", "isError"),
    ("McpToolConfig", "output_schema", "outputSchema"),
    ("McpToolConfig", "progress_steps", "progress"),
    ("McpToolConfig", "result", "text"),
    ("McpToolConfig", "structured_content", "structuredContent"),
    ("McpToolExecutionConfig", "task_support", "taskSupport"),
    ("MockConfig", "response", "return"),
    ("RequestTransformConfig", "forward_to", "forwardTo"),
    ("RequestTransformConfig", "rewrite_path", "rewritePath"),
];

/// The schema of a mock file.
pub fn mock_schema() -> &'static Value {
    static SCHEMA: OnceLock<Value> = OnceLock::new();
    SCHEMA.get_or_init(|| {
        let mut schema = schemars::schema_for!(super::MockCollectionConfig).to_value();
        if let Some(object) = schema.as_object_mut() {
            object.insert("$id".into(), SCHEMA_URL.into());
            object.insert("title".into(), "ferrimock mocks".into());
        }
        for (owner, key, alias) in ALIASES {
            if let Some(properties) = schema
                .pointer_mut(&format!("/$defs/{owner}/properties"))
                .and_then(Value::as_object_mut)
                && let Some(described) = properties.get(*key).cloned()
            {
                properties.insert((*alias).into(), described);
            }
        }
        schema
    })
}

/// A key the format does not have.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnknownKey {
    /// Where it is, such as `mocks[0].response`. Empty at the top.
    pub path: String,
    pub key: String,
    /// The key that was probably meant.
    pub meant: Option<String>,
    /// Name of the mock it is in.
    pub mock_id: Option<String>,
}

/// Every key of a mock file that the format does not have.
pub fn unknown_keys(file: &Value) -> Vec<UnknownKey> {
    let mut walk = Walk {
        root: mock_schema(),
        mock_id: None,
        found: Vec::new(),
    };
    walk.visit(&[mock_schema()], file, "");
    walk.found
}

struct Walk<'s> {
    root: &'s Value,
    mock_id: Option<String>,
    found: Vec<UnknownKey>,
}

impl<'s> Walk<'s> {
    /// The object schemas `schema` allows, references and unions resolved.
    fn alternatives(&self, schema: &'s Value, out: &mut Vec<&'s Map<String, Value>>) {
        let Some(object) = schema.as_object() else {
            return;
        };
        if let Some(target) = object.get("$ref").and_then(Value::as_str)
            && let Some(target) = target.strip_prefix('#')
            && let Some(target) = self.root.pointer(target)
        {
            self.alternatives(target, out);
        }
        for union in ["oneOf", "anyOf", "allOf"] {
            for part in object
                .get(union)
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
            {
                self.alternatives(part, out);
            }
        }
        out.push(object);
    }

    fn visit(&mut self, schemas: &[&'s Value], value: &Value, path: &str) {
        let mut allowed = Vec::new();
        for schema in schemas {
            self.alternatives(schema, &mut allowed);
        }
        match value {
            Value::Array(items) => {
                let of_items: Vec<&Value> = allowed.iter().filter_map(|s| s.get("items")).collect();
                for (i, item) in items.iter().enumerate() {
                    self.visit(&of_items, item, &format!("{path}[{i}]"));
                }
            }
            Value::Object(entries) => self.visit_object(&allowed, entries, path),
            _ => {}
        }
    }

    fn visit_object(
        &mut self,
        allowed: &[&'s Map<String, Value>],
        entries: &Map<String, Value>,
        path: &str,
    ) {
        let is_mock = path.starts_with("mocks[") && path.ends_with(']');
        if is_mock {
            self.mock_id = entries.get("id").and_then(Value::as_str).map(Into::into);
        }
        let named: Vec<&'s Map<String, Value>> = allowed
            .iter()
            .filter_map(|s| s.get("properties").and_then(Value::as_object))
            .collect();
        let patterns: Vec<(regex::Regex, &'s Value)> = allowed
            .iter()
            .filter_map(|s| s.get("patternProperties").and_then(Value::as_object))
            .flatten()
            .filter_map(|(pattern, schema)| Some((regex::Regex::new(pattern).ok()?, schema)))
            .collect();
        let any_key: Vec<&'s Value> = allowed
            .iter()
            .filter_map(|s| s.get("additionalProperties"))
            .filter(|schema| **schema != Value::Bool(false))
            .collect();
        for (key, value) in entries {
            let mut schemas: Vec<&Value> = named.iter().filter_map(|p| p.get(key)).collect();
            schemas.extend(
                patterns
                    .iter()
                    .filter(|(p, _)| p.is_match(key))
                    .map(|(_, s)| *s),
            );
            if schemas.is_empty() {
                schemas.clone_from(&any_key);
            }
            // Nothing named means anything goes, as in a JSON body.
            let closed = !named.is_empty() || !patterns.is_empty();
            if schemas.is_empty() && closed {
                let known: BTreeSet<&str> = named
                    .iter()
                    .flat_map(|p| p.keys())
                    .map(String::as_str)
                    .collect();
                self.found.push(UnknownKey {
                    path: path.into(),
                    key: key.clone(),
                    meant: closest(key, &known),
                    mock_id: self.mock_id.clone(),
                });
                continue;
            }
            let below = if path.is_empty() {
                key.clone()
            } else {
                format!("{path}.{key}")
            };
            self.visit(&schemas, value, &below);
        }
        if is_mock {
            self.mock_id = None;
        }
    }
}

/// The known key that `key` is a slip of, if one is close enough.
fn closest(key: &str, known: &BTreeSet<&str>) -> Option<String> {
    let lower = key.to_lowercase();
    known
        .iter()
        .map(|name| (levenshtein_distance(&lower, &name.to_lowercase()), *name))
        .filter(|(distance, name)| *distance <= (name.len() / 3).clamp(1, 3))
        .min()
        .map(|(_, name)| name.to_string())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod tests {
    use super::*;

    fn found(yaml: &str) -> Vec<(String, String, Option<String>)> {
        unknown_keys(&crate::yaml::from_str(yaml).unwrap())
            .into_iter()
            .map(|k| (k.path, k.key, k.meant))
            .collect()
    }

    #[test]
    fn slips_are_found_where_they_are() {
        assert_eq!(
            found(
                "mock: []\nmocks:\n  - id: a\n    match: { GET: /a, bodyy: {} }\n    delai: 2s\n    response: { json: { statsu: 1 }, statsu: 404 }\n"
            ),
            [
                (String::new(), "mock".into(), Some("mocks".into())),
                ("mocks[0].match".into(), "bodyy".into(), Some("body".into())),
                ("mocks[0]".into(), "delai".into(), Some("delay".into())),
                (
                    "mocks[0].response".into(),
                    "statsu".into(),
                    Some("status".into())
                ),
            ]
        );
    }

    #[test]
    fn what_users_name_is_theirs() {
        assert_eq!(
            found(
                "vars: { anything: { goes: 1 } }\nmachines: { my_order: { states: [{ name: a, on: { go: b } }, { name: b }] } }\nmocks:\n  - id: a\n    match: { GET: /a, headers: { x-mine: y }, query: { q: z }, body: { $.a: 1 } }\n    response: { headers: { x-any: y }, json: { deep: { er: 1 } } }\n  - { id: b, match: 'GET /b', response: { 404: gone } }\n"
            ),
            []
        );
    }

    /// Reads the attributes, so that a new alias cannot be forgotten here.
    #[test]
    fn every_alias_is_in_the_schema() {
        let owner = regex::Regex::new(r"^\s*(?:pub )?struct (\w+)").unwrap();
        let alias = regex::Regex::new(r#"\balias = "(\w+)""#).unwrap();
        let field = regex::Regex::new(r"^\s+(?:pub )?(\w+): ").unwrap();
        let mut declared = BTreeSet::new();
        for source in [
            include_str!("ai.rs"),
            include_str!("mcp.rs"),
            include_str!("parser.rs"),
            include_str!("request_transform.rs"),
            include_str!("streaming.rs"),
            include_str!("matcher.rs"),
            include_str!("chaos.rs"),
            include_str!("invariants.rs"),
            include_str!("patches.rs"),
            include_str!("conformance.rs"),
            include_str!("serve.rs"),
        ] {
            let (mut within, mut names) = (String::new(), Vec::new());
            for line in source.lines() {
                if let Some(found) = owner.captures(line) {
                    within = found[1].to_string();
                    names.clear();
                }
                names.extend(alias.captures_iter(line).map(|c| c[1].to_string()));
                if let Some(found) = field.captures(line) {
                    let key = found[1].trim_end_matches("_config").to_string();
                    declared.extend(
                        std::mem::take(&mut names)
                            .into_iter()
                            .map(|n| (within.clone(), key.clone(), n)),
                    );
                }
            }
        }
        let listed: BTreeSet<_> = ALIASES
            .iter()
            .map(|(a, b, c)| ((*a).to_string(), (*b).to_string(), (*c).to_string()))
            .collect();
        assert_eq!(declared, listed);
        for (owner, _, name) in ALIASES {
            let place = format!("/$defs/{owner}/properties/{name}");
            assert!(mock_schema().pointer(&place).is_some(), "{place}");
        }
    }

    #[test]
    fn a_far_off_key_gets_no_guess() {
        assert_eq!(
            found("mocks: [{ id: a, match: 'GET /a', network_error: true, zebra: 1 }]"),
            [("mocks[0]".into(), "zebra".into(), None)]
        );
    }
}
