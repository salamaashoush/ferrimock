//! URL pattern parsing utilities

use crate::types::UrlPattern;
use std::fmt::Write;

/// The host and the path of what a mock file has under `url`.
///
/// `https://api.example.com/x` is `/x` at that host, as it is in JavaScript: a
/// server never sees the whole URL. After `exact:` it is what the request line
/// has, word for word, which is how a proxy gets it.
pub fn parse_url(url: &str) -> crate::Result<(Option<&str>, UrlPattern)> {
    let (host, path) = match UrlPattern::split_absolute_url(url) {
        Some((host, path)) => (Some(host), path),
        None => (None, url),
    };
    Ok((host, parse_url_pattern(path)?))
}

/// What a path of a mock file matches.
///
/// - `/orders` is that path, and `/orders?page=1` that path with that query
/// - `/orders/:id` and `/orders/{id}` have a segment that is captured
/// - `/files/*` is everything below `/files/`, as it is in JavaScript
/// - `~^/v[0-9]+/orders$` is a regular expression
/// - `exact:/a/*` takes every character as it is, which is what a recording needs
pub fn parse_url_pattern(pattern: &str) -> crate::Result<UrlPattern> {
    if let Some(url) = pattern.strip_prefix("exact:") {
        return Ok(UrlPattern::exact(url));
    }
    if let Some(regex) = pattern.strip_prefix('~') {
        return UrlPattern::regex(regex)
            .map_err(|e| crate::mp_err!("Invalid regex pattern '{regex}': {e}"));
    }
    if !pattern.starts_with(['/', '*']) {
        return Err(crate::mp_err!(
            "`{pattern}` is no path: one starts with `/`, and a regular expression with `~`"
        ));
    }
    if pattern.contains("/:") || pattern.contains("/{") {
        let regex = convert_express_to_regex(pattern);
        return UrlPattern::regex(&regex)
            .map_err(|e| crate::mp_err!("Invalid path pattern '{pattern}': {e}"));
    }
    if pattern.contains('*') {
        return UrlPattern::glob(pattern)
            .map_err(|e| crate::mp_err!("Invalid glob pattern '{pattern}': {e}"));
    }
    Ok(UrlPattern::exact(pattern))
}

/// Convert Express-style route pattern to regex with named captures
///
/// Examples:
/// - `/api/users/:id` → `^/api/users/(?P<id>[^/]+)$`
/// - `/api/users/{id}` → `^/api/users/(?P<id>[^/]+)$`
/// - `/api/users/:user_id/files/:file_id` → `^/api/users/(?P<user_id>[^/]+)/files/(?P<file_id>[^/]+)$`
/// - `/api/users/:id?` → `^/api/users(/(?P<id>[^/]+))?$` (optional param)
///
/// Supports:
/// - Named params: `:param_name` or `{param_name}` → `(?P<param_name>[^/]+)`
/// - Optional params: `:param?` → `(/(?P<param>[^/]+))?`
/// - Wildcards: `*` and `**` → `.*`
pub fn convert_express_to_regex(pattern: &str) -> String {
    let mut regex = String::from("^");
    let mut chars = pattern.chars().peekable();

    while let Some(ch) = chars.next() {
        match ch {
            '{' => {
                // Curly brace style parameter: {param_name}
                let mut param_name = String::new();

                // Collect parameter name until closing brace
                while let Some(&next_ch) = chars.peek() {
                    if next_ch == '}' {
                        chars.next(); // consume '}'
                        break;
                    } else if next_ch.is_alphanumeric() || next_ch == '_' {
                        if let Some(c) = chars.next() {
                            param_name.push(c);
                        }
                    } else {
                        break;
                    }
                }

                if !param_name.is_empty() {
                    let _ = write!(regex, "(?P<{param_name}>[^/]+)");
                }
            }
            ':' => {
                // Colon style parameter: :param_name
                let mut param_name = String::new();
                let mut is_optional = false;

                // Collect parameter name
                while let Some(&next_ch) = chars.peek() {
                    if next_ch.is_alphanumeric() || next_ch == '_' {
                        if let Some(c) = chars.next() {
                            param_name.push(c);
                        }
                    } else if next_ch == '?' {
                        // Optional parameter
                        is_optional = true;
                        chars.next(); // consume '?'
                        break;
                    } else {
                        break;
                    }
                }

                if is_optional {
                    // For optional params, we need to backtrack and include the preceding / in the optional group
                    // Remove last character from regex if it's /
                    if regex.ends_with('/') {
                        regex.pop();
                        let _ = write!(regex, "(/(?P<{param_name}>[^/]+))?");
                    } else {
                        let _ = write!(regex, "(?P<{param_name}>[^/]+)?");
                    }
                } else {
                    let _ = write!(regex, "(?P<{param_name}>[^/]+)");
                }
            }
            '*' => {
                while chars.next_if_eq(&'*').is_some() {}
                regex.push_str(".*");
            }
            // Escape regex special characters (note: '{' is handled separately above for param syntax)
            '.' | '+' | '(' | ')' | '[' | ']' | '}' | '^' | '$' | '|' | '\\' | '?' => {
                regex.push('\\');
                regex.push(ch);
            }
            _ => {
                regex.push(ch);
            }
        }
    }

    regex.push('$');
    regex
}

/// Check if a string is a valid HTTP method
pub fn is_valid_http_method(s: &str) -> bool {
    matches!(
        s.to_uppercase().as_str(),
        "GET" | "POST" | "PUT" | "DELETE" | "PATCH" | "HEAD" | "OPTIONS" | "TRACE" | "CONNECT"
    )
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::needless_collect
)]
mod tests {
    use super::*;

    #[test]
    fn a_regular_expression_is_one_that_says_so() {
        let of = |text: &str| parse_url_pattern(text).unwrap();
        assert!(matches!(of("~^/api/users/\\d+$"), UrlPattern::Regex(_)));
        assert!(matches!(of("/wiki/Rust_(language)"), UrlPattern::Exact(_)));
        assert!(matches!(of("exact:/a/*"), UrlPattern::Exact(_)));
        for wrong in ["^/api/users$", "users/:id", "", "~["] {
            assert!(parse_url_pattern(wrong).is_err(), "{wrong}");
        }
    }

    #[test]
    fn test_parse_url_pattern_default_exact() {
        let pattern = parse_url_pattern("/api/users").expect("Failed to parse URL pattern");
        assert!(matches!(pattern, UrlPattern::Exact(_)));
    }

    #[test]
    fn test_parse_url_pattern_express_style() {
        let pattern = parse_url_pattern("/api/users/:id").expect("Failed to parse URL pattern");
        assert!(matches!(pattern, UrlPattern::Regex(_)));

        // Test that it matches and captures
        if let UrlPattern::Regex(regex) = pattern {
            assert!(regex.is_match("/api/users/123"));
            assert!(!regex.is_match("/api/users/"));
            assert!(!regex.is_match("/api/users/123/extra"));

            let caps = regex
                .captures("/api/users/456")
                .expect("Failed to capture regex groups");
            assert_eq!(
                caps.name("id").expect("id capture should exist").as_str(),
                "456"
            );
        }
    }

    #[test]
    fn test_parse_url_pattern_express_multiple_params() {
        let pattern = parse_url_pattern("/api/users/:user_id/files/:file_id")
            .expect("Failed to parse URL pattern");
        assert!(matches!(pattern, UrlPattern::Regex(_)));

        if let UrlPattern::Regex(regex) = pattern {
            assert!(regex.is_match("/api/users/123/files/456"));

            let caps = regex
                .captures("/api/users/abc/files/xyz")
                .expect("Failed to capture regex groups");
            assert_eq!(
                caps.name("user_id")
                    .expect("user_id capture should exist")
                    .as_str(),
                "abc"
            );
            assert_eq!(
                caps.name("file_id")
                    .expect("file_id capture should exist")
                    .as_str(),
                "xyz"
            );
        }
    }

    #[test]
    fn test_parse_url_pattern_auto_detect_glob() {
        let pattern = parse_url_pattern("/api/**/*.json").expect("Failed to parse URL pattern");
        assert!(matches!(pattern, UrlPattern::Glob(_)));
    }

    #[test]
    fn test_convert_express_to_regex_basic() {
        let regex_str = convert_express_to_regex("/api/users/:id");
        assert_eq!(regex_str, "^/api/users/(?P<id>[^/]+)$");
    }

    #[test]
    fn test_convert_express_to_regex_multiple_params() {
        let regex_str = convert_express_to_regex("/api/:version/users/:id");
        assert_eq!(regex_str, "^/api/(?P<version>[^/]+)/users/(?P<id>[^/]+)$");
    }

    #[test]
    fn test_convert_express_to_regex_optional_param() {
        let regex_str = convert_express_to_regex("/api/users/:id?");
        assert_eq!(regex_str, "^/api/users(/(?P<id>[^/]+))?$");
    }

    // ===========================================================================
    // Query string bracket tests - ensure literal brackets in query params
    // are NOT misdetected as regex patterns
    // ===========================================================================

    #[test]
    fn test_parse_url_pattern_php_array_brackets_in_query() {
        // PHP-style array params: fileIds[]=123
        let pattern =
            parse_url_pattern("/index.php?fileIds[]=10000000001&rm=preview_get_files_metadata")
                .expect("Failed to parse");
        assert!(
            matches!(pattern, UrlPattern::Exact(_)),
            "PHP array brackets in query string should be exact match, not regex"
        );
    }

    #[test]
    fn test_parse_url_pattern_nested_brackets_in_query() {
        // Nested query params: filter[status]=active
        let pattern = parse_url_pattern("/api/items?filter[status]=active&filter[type]=doc")
            .expect("Failed to parse");
        assert!(
            matches!(pattern, UrlPattern::Exact(_)),
            "Nested brackets in query string should be exact match"
        );
    }

    #[test]
    fn test_parse_url_pattern_multi_value_brackets_in_query() {
        // Multi-value params: fields[]=name&fields[]=id
        let pattern = parse_url_pattern("/api/users?fields[]=name&fields[]=id&fields[]=email")
            .expect("Failed to parse");
        assert!(
            matches!(pattern, UrlPattern::Exact(_)),
            "Multi-value brackets in query string should be exact match"
        );
    }

    #[test]
    fn test_parse_url_pattern_parentheses_in_query() {
        // OData-style filters: $filter=(name eq 'test')
        let pattern = parse_url_pattern("/api/search?$filter=(name eq 'test')&$top=10")
            .expect("Failed to parse");
        assert!(
            matches!(pattern, UrlPattern::Exact(_)),
            "Parentheses in query string should be exact match"
        );
    }

    #[test]
    fn test_parse_url_pattern_complex_recorded_url_with_query() {
        // Real recorded URLs should parse as exact matches
        let urls = [
            "/api/attributes:bulk?fileIds=10000000001&template=review",
            "/index.php?rm=gen204_batch_record",
            "/api/onboarding/experiences?context=all_files",
            "/api/v2/files/123?fields=name,size,modified_at",
        ];

        for url in &urls {
            let pattern =
                parse_url_pattern(url).unwrap_or_else(|e| panic!("Failed to parse '{url}': {e}"));
            assert!(
                matches!(pattern, UrlPattern::Exact(_)),
                "Recorded URL '{}' should be exact match, got {:?}",
                url,
                std::mem::discriminant(&pattern)
            );
        }
    }
}
