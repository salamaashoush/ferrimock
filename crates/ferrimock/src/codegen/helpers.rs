//! Helper utilities for template generation

use super::types::ResponseStructure;
use crate::type_detector::FieldType;
use serde_json::Value as JsonValue;

/// Detect which field is the pagination results array (results, items, data, etc.)
///
/// Only meaningful when the response actually paginates. The array this names is
/// sized by the `limit` variable, and `limit` exists only because the pagination
/// preamble binds it -- so naming an array here without pagination emits a
/// template that references an undefined variable and fails to render. Plenty of
/// unpaginated endpoints answer with an `entries` or `data` array; a search POST
/// returning `{"total_count": n, "entries": [...]}` is the ordinary case.
pub(super) fn detect_results_array_field(analysis: &ResponseStructure) -> Option<String> {
    analysis.pagination.as_ref()?;

    // Common field names for pagination results arrays
    let result_field_names = [
        "results", "items", "data", "entries", "records", "list", "objects",
    ];

    for (field, field_type) in &analysis.varying_fields {
        if result_field_names.contains(&field.as_str()) && matches!(field_type, FieldType::Array(_))
        {
            return Some(field.clone());
        }
    }
    // Named for what is in it, such as `users`: there is only one it can be.
    let mut lists = analysis
        .varying_fields
        .iter()
        .filter(|(_, field_type)| matches!(field_type, FieldType::Array(_)));
    match (lists.next(), lists.next()) {
        (Some((field, _)), None) => Some(field.clone()),
        _ => None,
    }
}

/// Recorded JSON as it can stand in a template: whatever is in it, it says only itself.
///
/// `{{` in a text would be read as the begin of an expression. JSON has another way to
/// write a brace, which a client reads as the same.
pub(super) fn literal(value: &JsonValue) -> String {
    value
        .to_string()
        .replace("{{", "{\\u007b")
        .replace("{%", "\\u007b%")
        .replace("{#", "\\u007b#")
}

/// The name of a field, in quotes.
pub(super) fn key(name: &str) -> String {
    literal(&JsonValue::from(name))
}
