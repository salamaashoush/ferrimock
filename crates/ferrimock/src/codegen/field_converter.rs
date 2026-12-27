//! Field type to Tera expression conversion
//!
//! This module handles the conversion of FieldType enums to Tera template expressions,
//! including support for complex types like arrays and objects with GraphQL context.

use crate::type_detector::FieldType;

use super::types::{EchoedField, EmitContext};

/// Convert a field type to a Tera expression, knowing where in the response the
/// field sits and what the request evidence says about it.
///
/// `path` is what the echo map is keyed by (`entries[].parent.id`); it is how a
/// value the request carried reaches a field that is not at the top level.
pub(super) fn field_type_to_tera_expr_at(
    field_name: &str,
    field_type: &FieldType,
    path: &str,
    extension: Option<&str>,
    ctx: EmitContext<'_>,
) -> String {
    if let Some(echo) = ctx.echo(path) {
        return EchoedField::expression(echo);
    }

    match field_type {
        FieldType::Array(pattern) => super::array_object::generate_tera_array(pattern, path, ctx),
        FieldType::Object(analysis) => {
            super::array_object::generate_tera_object_with_extension(analysis, path, extension, ctx)
        }
        FieldType::DownloadUrl { .. } if extension.is_some() => {
            field_type_to_tera_expr_with_context(field_name, field_type, extension)
        }
        FieldType::Affixed {
            prefix,
            suffix,
            value,
        } => {
            let of_list = ctx.position.and_then(|position| {
                let (FieldType::SequentialNumber { start, .. }
                | FieldType::RandomNumber {
                    min: Some(start), ..
                }) = &**value
                else {
                    return None;
                };
                Some(numbered(*start, position))
            });
            let value = of_list.unwrap_or_else(|| field_type_to_tera_expr(field_name, value));
            format!("\"{prefix}{}{suffix}\"", value.trim_matches('"'))
        }
        FieldType::Nullable { value, share } => {
            let value = field_type_to_tera_expr_at(field_name, value, path, extension, ctx);
            or_null(&value, *share)
        }
        // What tells the elements of a list apart has to differ, which a number drawn for
        // each would not.
        FieldType::SequentialNumber { start, .. }
        | FieldType::RandomNumber {
            min: Some(start), ..
        } if field_name == "id" && ctx.position.is_some() => {
            numbered(*start, ctx.position.unwrap_or("i"))
        }
        _ => field_type_to_tera_expr(field_name, field_type),
    }
}

/// The number of the element at `position` of a list that begins with `start`.
fn numbered(start: i64, position: &str) -> String {
    match start {
        0 => format!("{{{{ {position} }}}}"),
        start => format!("{{{{ {start} + {position} }}}}"),
    }
}

/// A value that is null as often as it was recorded so.
fn or_null(value: &str, share: f64) -> String {
    format!("{{% if fake_boolean(chance={share}) %}}null{{% else %}}{value}{{% endif %}}")
}

/// How many decimals a recorded number has.
fn decimals(number: f64) -> usize {
    let text = number.to_string();
    text.split_once('.')
        .map_or(0, |(_, decimals)| decimals.len())
}

/// Convert a field type to a Tera template expression
///
/// This function generates Tera template syntax from a detected field type.
/// It handles all field types including complex arrays and objects.
///
/// # Arguments
///
/// * `field_name` - Name of the field being converted
/// * `field_type` - The detected field type
///
/// # Returns
///
/// A string containing the Tera template expression for this field type
pub fn field_type_to_tera_expr(field_name: &str, field_type: &FieldType) -> String {
    match field_type {
        // Complex types with special handling
        FieldType::Array(pattern) => {
            super::array_object::generate_tera_array(pattern, field_name, EmitContext::plain())
        }
        FieldType::Object(analysis) => super::array_object::generate_tera_object_with_extension(
            analysis,
            field_name,
            None,
            EmitContext::plain(),
        ),

        FieldType::SequentialNumber { start, .. } => {
            // Ensure end > start to avoid empty range panic
            let end = if *start >= 1000 { start + 100 } else { 1000 };
            format!("{{{{ get_random(start={start}, end={end}) }}}}")
        }
        FieldType::RandomNumber { min, max } => {
            let start = min.unwrap_or(1);
            // The end is not drawn, and the most that was recorded can be.
            let mut end = max.map_or(1000, |max| max.saturating_add(i64::from(max > start)));
            // Ensure end > start to avoid empty range panic
            if end <= start {
                end = start + 100;
            }
            format!("{{{{ get_random(start={start}, end={end}) }}}}")
        }
        FieldType::RandomFloat { min, max } => {
            let start = min.unwrap_or(0.0);
            let mut end = max.unwrap_or(1000.0);
            // Ensure end > start to avoid empty range panic
            if end <= start {
                end = start + 100.0;
            }
            let decimals = decimals(start).max(decimals(end)).min(6);
            format!("{{{{ fake_float(min={start:?}, max={end:?}, decimals={decimals}) }}}}")
        }
        FieldType::Generated(generator) => format!("\"{{{{ {generator}() }}}}\""),
        FieldType::Affixed { .. } => field_type_to_tera_expr_at(
            field_name,
            field_type,
            field_name,
            None,
            EmitContext::plain(),
        ),
        FieldType::Nullable { value, share } => {
            or_null(&field_type_to_tera_expr(field_name, value), *share)
        }
        FieldType::UnixTimestamp => "{{ fake_unix_timestamp() }}".to_string(),
        FieldType::MillisecondTimestamp => "{{ fake_unix_timestamp() * 1000 }}".to_string(),
        FieldType::MicrosecondTimestamp => "{{ fake_unix_timestamp() * 1000000 }}".to_string(),

        // ID and identifier types
        FieldType::Uuid => "\"{{ uuid() }}\"".to_string(),
        FieldType::NumericStringId => "\"{{ fake_numeric_id() }}\"".to_string(),
        FieldType::RandomString => "\"{{ fake_alphanumeric(length=10) }}\"".to_string(),
        FieldType::Token => "\"{{ fake_token() }}\"".to_string(),
        FieldType::ETag => "\"{{ fake_etag() }}\"".to_string(),
        // Width and case are kept: a field of forty-character SHA-1s answered
        // with a thirty-two character MD5 is the wrong value, however right the
        // class is.
        FieldType::HexString { length, upper } => {
            let width = length.unwrap_or(32);
            format!("\"{{{{ fake_hex(length={width}, upper={upper}) }}}}\"")
        }
        FieldType::Base64 => "\"{{ fake_base64() }}\"".to_string(),

        // Date/time types
        FieldType::Timestamp { format } => {
            // Single-quoted: the expression is embedded in a JSON string, and a
            // double quote would have to be escaped there and would then reach
            // the template engine still escaped.
            format!("\"{{{{ fake_timestamp(format='{}') }}}}\"", format.name())
        }
        FieldType::IsoDate { format } => {
            format!("\"{{{{ fake_iso_date(format='{}') }}}}\"", format.name())
        }

        // Person/contact types
        FieldType::Email => "\"{{ fake_email() }}\"".to_string(),
        FieldType::Username => "\"{{ fake_username() }}\"".to_string(),
        FieldType::Name => "\"{{ fake_name() }}\"".to_string(),
        FieldType::PhoneNumber => "\"{{ fake_phone() }}\"".to_string(),

        // Text types
        FieldType::Sentence => "\"{{ fake_sentence(word_count=8) }}\"".to_string(),
        FieldType::Paragraph => "\"{{ fake_paragraph(sentence_count=3) }}\"".to_string(),

        // Network types
        FieldType::Url => "\"{{ fake_url() }}\"".to_string(),
        FieldType::IpAddress => "\"{{ fake_ipv4() }}\"".to_string(),
        FieldType::ApiEndpoint => "\"{{ fake_api_endpoint() }}\"".to_string(),

        // File types
        FieldType::FileName => "\"{{ fake_filename() }}\"".to_string(),
        FieldType::FileSize => "{{ fake_file_size(min=1000, max=10000000) }}".to_string(),
        FieldType::FilePath => "\"{{ fake_file_path() }}\"".to_string(),
        FieldType::MimeType => "\"{{ fake_mime_type() }}\"".to_string(),
        FieldType::ImageUrl => "\"{{ fake_png_data_uri() }}\"".to_string(),
        FieldType::DownloadUrl { sample_url } => {
            generate_download_url_template(sample_url.as_deref())
        }
        FieldType::DataUri { mime_type } => generate_data_uri_template(mime_type.as_deref()),

        // Location types
        FieldType::Latitude => "{{ fake_latitude() }}".to_string(),
        FieldType::Longitude => "{{ fake_longitude() }}".to_string(),
        FieldType::CountryCode => "\"{{ fake_country_code() }}\"".to_string(),
        FieldType::PostalCode => "\"{{ fake_postal_code() }}\"".to_string(),
        FieldType::LocaleCode => "\"{{ fake_locale() }}\"".to_string(),
        FieldType::Timezone => "\"{{ fake_timezone() }}\"".to_string(),
        FieldType::CurrencyCode => "\"{{ fake_currency_code() }}\"".to_string(),

        // Version/semantic types
        FieldType::Semver => "\"{{ fake_semver() }}\"".to_string(),

        // Boolean type
        // A flag keeps the spelling the field used. A `"1"` answered `"true"`
        // is the right class and a value the client cannot parse.
        FieldType::Boolean { spelling } => match spelling {
            crate::type_detector::BooleanSpelling::TrueFalse => "{{ fake_boolean() }}".to_string(),
            other => format!("{{{{ fake_boolean(spelling='{}') }}}}", other.name()),
        },

        // Constant value
        FieldType::Constant(value) => super::helpers::literal(value),

        // A number, timestamp or flag the recording wrote as text. Same
        // generator, quoted, so the client parses the type it recorded.
        FieldType::Stringified(inner) => {
            let bare = field_type_to_tera_expr(field_name, inner);
            if bare.starts_with('"') {
                bare
            } else {
                format!("\"{bare}\"")
            }
        }

        // Categorical/enum type
        FieldType::Categorical { values } => {
            // A template has no way to write a quote inside of quotes.
            let plain = |value: &&String| {
                !value.contains(|c: char| c.is_control() || matches!(c, '"' | '\\' | '{' | '}'))
            };
            let known: Vec<String> = values
                .iter()
                .filter(plain)
                .map(|value| format!("\"{value}\""))
                .collect();
            match (known.is_empty(), values.first()) {
                (true, Some(value)) => super::helpers::literal(&value.as_str().into()),
                (true, None) => "\"{{ uuid() }}\"".to_string(),
                (false, _) => format!("\"{{{{ [{}] | random_choice }}}}\"", known.join(", ")),
            }
        }

        // Pagination URL
        FieldType::PaginationUrl(pattern) => {
            use crate::type_detector::PaginationScheme;

            let static_qs = pattern
                .static_params
                .iter()
                .map(|(k, v)| format!("{}={}", urlencoding::encode(k), urlencoding::encode(v)))
                .collect::<Vec<_>>()
                .join("&");

            let dynamic_part = match &pattern.pagination_scheme {
                PaginationScheme::PageBased {
                    page_key,
                    limit_key,
                    sample_limit,
                    ..
                } => {
                    let mut parts = vec![format!(
                        "{}={{{{ get_random(start=1, end=100) }}}}",
                        page_key
                    )];
                    if let (Some(lk), Some(sl)) = (limit_key, sample_limit) {
                        parts.push(format!("{lk}={sl}"));
                    }
                    parts.join("&")
                }
                PaginationScheme::CursorBased { cursor_key, .. } => {
                    format!("{cursor_key}={{{{ fake_token() }}}}")
                }
            };

            let sep = if static_qs.is_empty() { "" } else { "&" };
            format!(
                "\"{}?{}{}{}\"",
                pattern.base_url.trim_end_matches('?'),
                static_qs,
                sep,
                dynamic_part
            )
        }
    }
}

/// Generate Tera expression for a field with additional context (e.g., file extension)
///
/// This is used when we have additional context that can improve the template generation
pub fn field_type_to_tera_expr_with_context(
    field_name: &str,
    field_type: &FieldType,
    extension: Option<&str>,
) -> String {
    match field_type {
        FieldType::DownloadUrl { sample_url } => {
            // Use extension context if available, otherwise use sample URL
            let file_type = extension.or_else(|| {
                sample_url.as_ref().and_then(|url| {
                    let url_lower = url.to_lowercase();
                    if url_lower.contains(".pdf") || url_lower.contains("pdf") {
                        Some("pdf")
                    } else if url_lower.contains(".png") {
                        Some("png")
                    } else if url_lower.contains(".jpg") || url_lower.contains(".jpeg") {
                        Some("jpeg")
                    } else {
                        None
                    }
                })
            });

            match file_type {
                Some("pdf") => "\"{{ fake_pdf_data_uri() }}\"".to_string(),
                Some("png") => "\"{{ fake_png_data_uri() }}\"".to_string(),
                Some("jpeg" | "jpg") => "\"{{ fake_jpeg_data_uri() }}\"".to_string(),
                _ => "\"{{ fake_download_url() }}\"".to_string(),
            }
        }
        _ => field_type_to_tera_expr(field_name, field_type),
    }
}

/// Detect file type from URL and generate appropriate template
pub fn generate_download_url_template(sample_url: Option<&str>) -> String {
    if let Some(url) = sample_url {
        let url_lower = url.to_lowercase();

        // Check for PDF
        if url_lower.contains(".pdf") || url_lower.contains("pdf") {
            return "\"{{ fake_pdf_data_uri() }}\"".to_string();
        }

        // Check for PNG
        if url_lower.contains(".png") {
            return "\"{{ fake_png_data_uri() }}\"".to_string();
        }

        // Check for JPEG/JPG
        if url_lower.contains(".jpg") || url_lower.contains(".jpeg") {
            return "\"{{ fake_jpeg_data_uri() }}\"".to_string();
        }
    }

    // Default to fake_download_url if no file type detected
    "\"{{ fake_download_url() }}\"".to_string()
}

/// Generate data URI template based on detected mime type
pub fn generate_data_uri_template(mime_type: Option<&str>) -> String {
    if let Some(mime) = mime_type {
        let mime_lower = mime.to_lowercase();

        // Check for PNG
        if mime_lower.contains("image/png") {
            return "\"{{ fake_png_data_uri() }}\"".to_string();
        }

        // Check for JPEG
        if mime_lower.contains("image/jpeg") || mime_lower.contains("image/jpg") {
            return "\"{{ fake_jpeg_data_uri() }}\"".to_string();
        }

        // Check for PDF
        if mime_lower.contains("application/pdf") {
            return "\"{{ fake_pdf_data_uri() }}\"".to_string();
        }
    }

    // Default to PNG data URI if no mime type detected or unknown type
    "\"{{ fake_png_data_uri() }}\"".to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::type_detector::FieldType;

    #[test]
    fn test_random_number_equal_min_max() {
        // Edge case: min == max should not create empty range
        let field_type = FieldType::RandomNumber {
            min: Some(5),
            max: Some(5),
        };

        let template = field_type_to_tera_expr("test_field", &field_type);

        // Should generate end > start
        assert!(
            template.contains("get_random(start=5, end=105)"),
            "Expected get_random(start=5, end=105) but got: {template}"
        );
    }

    #[test]
    fn test_random_number_max_less_than_min() {
        // Edge case: max < min should not create empty range
        let field_type = FieldType::RandomNumber {
            min: Some(100),
            max: Some(50),
        };

        let template = field_type_to_tera_expr("test_field", &field_type);

        // Should generate end > start (start=100, end=200)
        assert!(
            template.contains("get_random(start=100, end=200)"),
            "Expected get_random(start=100, end=200) but got: {template}"
        );
    }

    #[test]
    fn test_random_float_equal_min_max() {
        // Edge case: min == max should not create empty range
        let field_type = FieldType::RandomFloat {
            min: Some(2.5),
            max: Some(2.5),
        };

        let template = field_type_to_tera_expr("test_field", &field_type);

        // Should generate end > start
        assert!(
            template.contains("fake_float(min=2.5, max=102.5, decimals=1)"),
            "Expected fake_float(min=2.5, max=102.5, decimals=1) but got: {template}"
        );
    }

    #[test]
    fn test_sequential_number_large_start() {
        // Edge case: start >= 1000 should not create empty range
        let field_type = FieldType::SequentialNumber {
            start: 1000,
            step: 1,
        };

        let template = field_type_to_tera_expr("test_field", &field_type);

        // Should generate end > start (start=1000, end=1100)
        assert!(
            template.contains("get_random(start=1000, end=1100)"),
            "Expected get_random(start=1000, end=1100) but got: {template}"
        );
    }

    #[test]
    fn test_sequential_number_normal_range() {
        // Normal case: start < 1000
        let field_type = FieldType::SequentialNumber { start: 1, step: 1 };

        let template = field_type_to_tera_expr("test_field", &field_type);

        // Should use default end=1000
        assert!(
            template.contains("get_random(start=1, end=1000)"),
            "Expected get_random(start=1, end=1000) but got: {template}"
        );
    }

    #[test]
    fn test_random_number_normal_range() {
        // Normal case: valid range
        let field_type = FieldType::RandomNumber {
            min: Some(1),
            max: Some(100),
        };

        let template = field_type_to_tera_expr("test_field", &field_type);

        // Should use the provided range, whose end `get_random` does not draw
        assert!(
            template.contains("get_random(start=1, end=101)"),
            "Expected get_random(start=1, end=101) but got: {template}"
        );
    }
}
