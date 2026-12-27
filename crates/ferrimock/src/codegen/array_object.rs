//! Array and object template generation
//!
//! This module handles generation of Tera templates for complex types like arrays and objects.

use crate::type_detector::{ArrayPattern, FieldType, ObjectAnalysis};

use super::field_converter::{field_type_to_tera_expr_at, field_type_to_tera_expr_with_context};
use super::file_detection::extract_file_extension;
use super::helpers::{key, literal};
use super::together::Together;
use super::types::{EmitContext, child_path, element_path};

/// Generate Tera template for an array
///
/// # Edge Cases
/// The `sample_size_range` comes from analyzing actual API responses. Common edge cases:
/// - Arrays that are sometimes empty `[]` and sometimes have 1 item: `(min=0, max=1)`
/// - Arrays that always have exactly 1 item: `(min=1, max=1)`
///
/// We must ensure the generated `get_random(start, end)` call always has `start < end`
/// to avoid panics from rand's empty range check.
pub(super) fn generate_tera_array(
    pattern: &ArrayPattern,
    path: &str,
    ctx: EmitContext<'_>,
) -> String {
    let (min, max) = pattern.sample_size_range;

    if !pattern.is_homogeneous {
        return generate_mixed_elements(pattern, path, ctx);
    }

    let elements = element_path(path);
    let ctx = ctx.element("i");
    let element_expr =
        field_type_to_tera_expr_at("element", &pattern.element_type, &elements, None, ctx);

    let is_complex = matches!(
        pattern.element_type,
        FieldType::Object(_) | FieldType::Array(_)
    );

    // An array the recording only ever showed empty is answered empty. Filling
    // it invents a list the API never returned, and the client that reads its
    // length sees something that never happened.
    if max == 0 {
        return "[]".to_string();
    }

    // One is made for each record that has it.
    let range = list_range(min, max, 20);

    if is_complex {
        format!(
            "[\n        {{% for i in {range} %}}\n        {element_expr}{{% if not loop.last %}},{{% endif %}}\n        {{% endfor %}}\n      ]"
        )
    } else {
        format!(
            "[{{% for i in {range} %}}{element_expr}{{% if not loop.last %}}, {{% endif %}}{{% endfor %}}]"
        )
    }
}

/// As many turns as the recorded lists had elements, but at least one: a list that was
/// also seen empty says more when it is not. And at most `most`.
pub(super) fn list_range(min: usize, max: usize, most: usize) -> String {
    let (min, max) = (min.clamp(1, most), max.clamp(1, most));
    if min >= max {
        format!("range(end={max})")
    } else {
        format!("range(end=get_random(start={min}, end={}))", max + 1)
    }
}

/// Answer an array whose elements are not all the same shape.
///
/// A mixed listing used to be answered with `[]`, which drops every element the
/// recording carried and fails shape equality for the whole response. Spelling
/// the positions out keeps the sequence of kinds that was recorded -- a file
/// where a file was, a folder where a folder was -- while still generating
/// their values. With no shapes to go on there is nothing better than the empty
/// array.
fn generate_mixed_elements(pattern: &ArrayPattern, path: &str, ctx: EmitContext<'_>) -> String {
    if pattern.element_shapes.is_empty() {
        return "[]".to_string();
    }

    let element = element_path(path);
    // They are written one by one, so that there is no turn to count.
    let ctx = EmitContext {
        position: None,
        ..ctx
    };
    let elements: Vec<String> = pattern
        .element_shapes
        .iter()
        .map(|shape| field_type_to_tera_expr_at("element", shape, &element, None, ctx))
        .collect();

    format!("[\n        {}\n      ]", elements.join(",\n        "))
}

/// Generate Tera array template that uses `limit` for pagination results
pub(super) fn generate_tera_array_with_limit(
    pattern: &ArrayPattern,
    path: &str,
    ctx: EmitContext<'_>,
) -> String {
    if !pattern.is_homogeneous {
        return generate_mixed_elements(pattern, path, ctx);
    }

    let elements = element_path(path);
    let element_expr =
        field_type_to_tera_expr_at("element", &pattern.element_type, &elements, None, ctx);
    let is_complex = matches!(
        pattern.element_type,
        FieldType::Object(_) | FieldType::Array(_)
    );

    // `count` comes from the pagination preamble. Defaulting keeps the template
    // renderable if it is ever emitted without one -- an unrendered mock returns
    // a 500 to the app under test, which is far worse than a differently sized
    // array.
    let count = "range(end=count | default(value=20))";
    if is_complex {
        format!(
            "[\n        {{% for i in {count} %}}\n        {element_expr}{{% if not loop.last %}},{{% endif %}}\n        {{% endfor %}}\n      ]"
        )
    } else {
        format!(
            "[{{% for i in {count} %}}{element_expr}{{% if not loop.last %}}, {{% endif %}}{{% endfor %}}]"
        )
    }
}

/// Generate Tera template for an object with file extension context
pub(super) fn generate_tera_object_with_extension(
    analysis: &ObjectAnalysis,
    path: &str,
    parent_extension: Option<&str>,
    ctx: EmitContext<'_>,
) -> String {
    if analysis.varying_fields.is_empty() && analysis.constant_fields.is_empty() {
        return "{}".to_string();
    }

    let mut fields = Vec::new();
    let together = Together::of(
        &analysis.varying_fields,
        &analysis.constant_fields,
        path,
        ctx,
    );

    // Detect file extension from this object or parent context
    let file_extension = extract_file_extension(analysis, parent_extension);

    for (field, field_type) in &analysis.varying_fields {
        let field_path = child_path(path, field);

        // A field that repeated what the request carried echoes it back,
        // wherever in the response it sits. Nothing generated can be more right
        // than the value the request itself named.
        let echoed = ctx
            .echo(&field_path)
            .map(super::types::EchoedField::expression);

        // Check if this field matches a GraphQL variable next
        let graphql_var_expr =
            super::generator::try_graphql_variable_expression_for_nested(field, ctx.graphql);

        let expr = if let Some(echo) = echoed {
            echo
        } else if let Some(gql_expr) = graphql_var_expr {
            // Use GraphQL variable extraction
            gql_expr
        } else if let Some(shared) = together.expression(field) {
            shared
        } else {
            match field_type {
                FieldType::DownloadUrl { .. } if file_extension.is_some() => {
                    // For download URLs, use file extension context
                    field_type_to_tera_expr_with_context(
                        field,
                        field_type,
                        file_extension.as_deref(),
                    )
                }
                // Handle URLs that should be download URLs in file objects
                FieldType::Url
                    if file_extension.is_some()
                        && (field.contains("download_url") || field.contains("download")) =>
                {
                    // Treat as download URL with file extension
                    field_type_to_tera_expr_with_context(
                        field,
                        &FieldType::DownloadUrl { sample_url: None },
                        file_extension.as_deref(),
                    )
                }
                FieldType::Object(nested_analysis) if file_extension.is_some() => {
                    // Pass extension context to nested objects
                    generate_tera_object_with_extension(
                        nested_analysis,
                        &field_path,
                        file_extension.as_deref(),
                        ctx,
                    )
                }
                FieldType::Object(nested_analysis) => {
                    generate_tera_object_with_extension(nested_analysis, &field_path, None, ctx)
                }
                FieldType::Array(array_pattern) => {
                    generate_tera_array(array_pattern, &field_path, ctx)
                }
                _ => field_type_to_tera_expr_at(field, field_type, &field_path, None, ctx),
            }
        };
        fields.push(format!("{}: {expr}", key(field)));
    }

    for (field, value) in &analysis.constant_fields {
        let value_str = literal(value);
        fields.push(format!("{}: {value_str}", key(field)));
    }

    let fields_str = fields.join(", ");
    format!("{}{{{fields_str}}}", together.preamble())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::type_detector::{ArrayPattern, FieldType};

    #[test]
    fn a_mixed_array_keeps_the_kinds_it_recorded() {
        // A listing of two different kinds. Answering `[]` would drop both and
        // fail shape equality for the whole response.
        let pattern = ArrayPattern {
            element_type: FieldType::RandomString,
            is_homogeneous: false,
            sample_size_range: (2, 2),
            element_shapes: vec![FieldType::Email, FieldType::Uuid],
        };

        let template = generate_tera_array(&pattern, "items", EmitContext::plain());

        assert_ne!(template.trim(), "[]", "a mixed array must not answer empty");
        assert!(
            template.contains("fake_email") && template.contains("uuid"),
            "each recorded position should keep its own kind, got: {template}"
        );

        // The paginated form has to agree; it is the same array.
        let paginated = generate_tera_array_with_limit(&pattern, "items", EmitContext::plain());
        assert_ne!(paginated.trim(), "[]");
    }

    #[test]
    fn an_array_of_scalars_separates_its_elements_with_real_syntax() {
        // `{ if not loop.last }` is literal text to the engine, so it reached
        // the client inside the array and the whole body stopped being JSON.
        let pattern = ArrayPattern {
            element_type: FieldType::RandomString,
            is_homogeneous: true,
            sample_size_range: (2, 5),
            element_shapes: Vec::new(),
        };

        let template = generate_tera_array(&pattern, "items", EmitContext::plain());
        assert!(
            !template.contains("{ if not loop.last }"),
            "the separator has to be a tag the engine reads: {template}"
        );
        assert!(template.contains("{% if not loop.last %}"));
    }

    #[test]
    fn an_array_only_ever_recorded_empty_is_answered_empty() {
        // Filling it invents a list the API never returned, and a client that
        // reads its length sees something that never happened.
        let pattern = ArrayPattern {
            element_type: FieldType::RandomString,
            is_homogeneous: true,
            sample_size_range: (0, 0),
            element_shapes: Vec::new(),
        };

        assert_eq!(
            generate_tera_array(&pattern, "items", EmitContext::plain()).trim(),
            "[]"
        );
    }

    #[test]
    fn a_mixed_array_with_nothing_to_go_on_is_still_empty() {
        let pattern = ArrayPattern {
            element_type: FieldType::RandomString,
            is_homogeneous: false,
            sample_size_range: (0, 0),
            element_shapes: Vec::new(),
        };

        assert_eq!(
            generate_tera_array(&pattern, "items", EmitContext::plain()).trim(),
            "[]"
        );
    }

    #[test]
    fn test_generate_tera_array_prevents_empty_range() {
        // Test case that previously caused panic: min=0, max=1
        // This would result in start=1, end=1 which causes get_random to panic
        let pattern = ArrayPattern {
            element_type: FieldType::RandomString,
            is_homogeneous: true,
            sample_size_range: (0, 1),
            element_shapes: Vec::new(),
        };

        let template = generate_tera_array(&pattern, "items", EmitContext::plain());

        // Nothing is drawn where there is only one length left
        assert!(
            template.contains("range(end=1)"),
            "Expected range(end=1) but got: {template}"
        );
    }

    #[test]
    fn test_generate_tera_array_single_element() {
        // Another edge case: array always has exactly 1 element
        let pattern = ArrayPattern {
            element_type: FieldType::RandomString,
            is_homogeneous: true,
            sample_size_range: (1, 1),
            element_shapes: Vec::new(),
        };

        let template = generate_tera_array(&pattern, "items", EmitContext::plain());

        // Every recording had one element, so the answer has one
        assert!(
            template.contains("range(end=1)"),
            "Expected range(end=1) but got: {template}"
        );
    }

    #[test]
    fn test_generate_tera_array_normal_range() {
        // Normal case: valid range
        let pattern = ArrayPattern {
            element_type: FieldType::RandomString,
            is_homogeneous: true,
            sample_size_range: (2, 10),
            element_shapes: Vec::new(),
        };

        let template = generate_tera_array(&pattern, "items", EmitContext::plain());

        // Should use the provided range (clamped to min=1)
        assert!(
            template.contains("get_random(start=2, end=11)"),
            "Expected get_random(start=2, end=11) but got: {template}"
        );
    }

    #[test]
    fn test_generate_tera_array_zero_min() {
        // Edge case: min=0 should be clamped to 1
        let pattern = ArrayPattern {
            element_type: FieldType::RandomString,
            is_homogeneous: true,
            sample_size_range: (0, 5),
            element_shapes: Vec::new(),
        };

        let template = generate_tera_array(&pattern, "items", EmitContext::plain());

        // min should be clamped to 1
        assert!(
            template.contains("get_random(start=1, end=6)"),
            "Expected get_random(start=1, end=6) but got: {template}"
        );
    }

    #[test]
    fn test_generate_tera_array_large_max() {
        // Edge case: max > 20 should be clamped to 20
        let pattern = ArrayPattern {
            element_type: FieldType::RandomString,
            is_homogeneous: true,
            sample_size_range: (5, 100),
            element_shapes: Vec::new(),
        };

        let template = generate_tera_array(&pattern, "items", EmitContext::plain());

        // max should be clamped to 20
        assert!(
            template.contains("get_random(start=5, end=21)"),
            "Expected get_random(start=5, end=21) but got: {template}"
        );
    }

    #[test]
    fn test_generate_tera_array_complex_type() {
        // Test with complex type (object) - should use multi-line format
        let pattern = ArrayPattern {
            element_type: FieldType::Object(Box::new(crate::type_detector::ObjectAnalysis {
                varying_fields: vec![],
                constant_fields: vec![],
            })),
            is_homogeneous: true,
            sample_size_range: (1, 5),
            element_shapes: Vec::new(),
        };

        let template = generate_tera_array(&pattern, "items", EmitContext::plain());

        // Should use multi-line format with newlines
        assert!(
            template.contains("[\n"),
            "Expected multi-line format for complex type"
        );
        assert!(
            template.contains("get_random(start=1, end=6)"),
            "Expected get_random(start=1, end=6) but got: {template}"
        );
    }
}
