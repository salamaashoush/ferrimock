//! Test mock matching
//!
//! Enhanced mock testing with header/body support and response rendering.

use super::ui;
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method};
use base64::Engine;
use colored::Colorize;
use ferrimock::engine::{MockMatcher, MockRegistry, ResponseGeneratorExt};
use serde_json::json;

// Icons for debug output
const CHECK_ICON: &str = "+";
const CROSS_ICON: &str = "-";

/// Determine if a content-type represents binary data
fn is_binary_content_type(content_type: &str) -> bool {
    let content_type_lower = content_type.to_lowercase();

    // Binary types
    if content_type_lower.starts_with("image/")
        || content_type_lower.starts_with("video/")
        || content_type_lower.starts_with("audio/")
        || content_type_lower.starts_with("application/pdf")
        || content_type_lower.starts_with("application/octet-stream")
        || content_type_lower.starts_with("application/zip")
        || content_type_lower.starts_with("application/gzip")
        || content_type_lower.starts_with("font/")
    {
        return true;
    }

    // Text types
    if content_type_lower.starts_with("text/")
        || content_type_lower.starts_with("application/json")
        || content_type_lower.starts_with("application/xml")
        || content_type_lower.starts_with("application/javascript")
        || content_type_lower.contains("charset")
    {
        return false;
    }

    // Default to false for unknown types
    false
}

/// Parameters for mock match testing
pub struct TestMockParams {
    pub method_str: String,
    pub path: String,
    pub query: Option<String>,
    pub headers: Vec<String>,
    pub body: Option<String>,
    pub render: bool,
    pub debug: bool,
    pub mock_file: Option<String>,
    pub json: bool,
}

/// Test mock matching with enhanced options
#[allow(clippy::large_futures)]
pub async fn test_mock_match(params: TestMockParams) -> anyhow::Result<()> {
    let TestMockParams {
        ref method_str,
        ref path,
        ref query,
        ref headers,
        ref body,
        render,
        debug,
        ref mock_file,
        json,
    } = params;

    // Smart URL parsing: extract query from path if not provided explicitly
    let (clean_path, final_query) = if query.is_none() && path.contains('?') {
        if let Some((before, after)) = path.split_once('?') {
            (before.to_string(), Some(after.to_string()))
        } else {
            (path.clone(), query.clone())
        }
    } else {
        (path.clone(), query.clone())
    };

    // JSON output path - early return with clean JSON
    if json {
        return test_mock_match_json(
            method_str,
            &clean_path,
            &final_query,
            headers,
            body,
            render,
            mock_file,
        )
        .await;
    }

    let header_map = parse_headers(headers)?;
    let body_bytes = read_body(body.as_deref())?;
    let registry = MockRegistry::new();
    let default_path = crate::config::mocks_dir();
    let mocks = std::path::Path::new(mock_file.as_deref().unwrap_or(&default_path));
    super::load_path(&registry, mocks)
        .await
        .map_err(|e| anyhow::anyhow!("Failed to load mocks: {e}"))?;
    let method = method_str
        .to_uppercase()
        .parse::<Method>()
        .map_err(|_| anyhow::anyhow!("Invalid HTTP method: {method_str}"))?;
    let matcher = MockMatcher::new(registry);
    if debug {
        show_debug_matching(
            &matcher,
            &method,
            &clean_path,
            final_query.as_deref(),
            &header_map,
            body_bytes.as_deref(),
        );
        crate::say!();
    }

    let Some(matched) = matcher.find_match(
        &method,
        &clean_path,
        final_query.as_deref(),
        &header_map,
        body_bytes.as_deref(),
    ) else {
        let hint = if debug {
            ""
        } else {
            ". `--explain` says what each one failed on"
        };
        anyhow::bail!("no mock answers {method} {path}{hint}");
    };

    let mock = &matched.mock;
    println!(
        "{}  {}  {}",
        ui::success(&mock.id),
        ui::number(mock.response.status.as_u16()),
        ui::dim(mock.source_file.as_deref().unwrap_or_default())
    );
    let mut request = ferrimock::types::RequestContext::new();
    request.captures.clone_from(&matched.captures);
    for (name, value) in &request.decoded_captures() {
        crate::say!("{}", ui::kv(name, value));
    }
    if !render {
        return Ok(());
    }

    let answer = mock
        .response
        .generate_dynamic(
            method.as_str(),
            &clean_path,
            final_query.as_deref(),
            &header_map,
            body_bytes.as_deref(),
            matched.captures.clone(),
            mock.vars.as_ref(),
        )
        .await
        .map_err(|e| anyhow::anyhow!("the response does not render: {e}"))?;
    crate::say!();
    let status = answer.status.unwrap_or(mock.response.status);
    crate::say!("{}", ui::emphasis(&format!("HTTP {status}")));
    for (name, value) in &mock.response.headers {
        crate::say!("{name}: {value}");
    }
    for (name, value) in answer.headers.iter().flatten() {
        crate::say!("{name}: {value}");
    }
    crate::say!();
    let text = String::from_utf8_lossy(&answer.body);
    match serde_json::from_str::<serde_json::Value>(&text) {
        Ok(json) => println!("{}", serde_json::to_string_pretty(&json)?),
        Err(_) => println!("{text}"),
    }
    Ok(())
}

/// `Name: Value`, as curl takes them.
fn parse_headers(headers: &[String]) -> anyhow::Result<HeaderMap> {
    let mut map = HeaderMap::new();
    for header in headers {
        let (name, value) = header
            .split_once(':')
            .ok_or_else(|| anyhow::anyhow!("{header:?} is no header: write `Name: Value`"))?;
        map.append(
            HeaderName::try_from(name.trim())?,
            HeaderValue::from_str(value.trim())?,
        );
    }
    Ok(map)
}

/// A body, or the content of `@FILE`.
fn read_body(body: Option<&str>) -> anyhow::Result<Option<Vec<u8>>> {
    let Some(body) = body else {
        return Ok(None);
    };
    let Some(file) = body.strip_prefix('@') else {
        return Ok(Some(body.as_bytes().to_vec()));
    };
    std::fs::read(file)
        .map(Some)
        .map_err(|e| anyhow::anyhow!("could not read {file}: {e}"))
}

/// JSON output path - clean and separate from UI code
#[allow(clippy::ref_option, clippy::large_futures)]
async fn test_mock_match_json(
    method_str: &str,
    path: &str,
    query: &Option<String>,
    headers: &[String],
    body: &Option<String>,
    render: bool,
    mock_file: &Option<String>,
) -> anyhow::Result<()> {
    let method = method_str
        .to_uppercase()
        .parse::<Method>()
        .map_err(|_| anyhow::anyhow!("Invalid HTTP method: {method_str}"))?;

    let header_map = parse_headers(headers)?;
    let body_bytes = read_body(body.as_deref())?;

    let registry = MockRegistry::new();
    let default_path = crate::config::mocks_dir();
    let mocks = std::path::Path::new(mock_file.as_deref().unwrap_or(&default_path));
    super::load_path(&registry, mocks)
        .await
        .map_err(|e| anyhow::anyhow!("Failed to load mocks: {e}"))?;

    let matcher = MockMatcher::new(registry.clone());

    // Find match
    let mock_result = matcher.find_match(
        &method,
        path,
        query.as_deref(),
        &header_map,
        body_bytes.as_deref(),
    );

    // Build JSON output
    let captures = mock_result.as_ref().map_or_else(Default::default, |m| {
        let mut request = ferrimock::types::RequestContext::new();
        request.captures.clone_from(&m.captures);
        request.decoded_captures()
    });

    let mut output = json!({
      "matched": mock_result.is_some(),
      "mock_id": mock_result.as_ref().map(|m| &m.mock.id),
      "priority": mock_result.as_ref().map(|m| m.mock.priority),
      "response_status": mock_result.as_ref().map(|m| m.mock.response.status.as_u16()),
      "captures": captures,
    });

    // Render response if requested
    if render && let Some(mock_match) = &mock_result {
        let response_generator = &mock_match.mock.response;

        match response_generator
            .generate_dynamic(
                method.as_str(),
                path,
                query.as_deref(),
                &header_map,
                body_bytes.as_deref(),
                mock_match.captures.clone(),
                mock_match.mock.vars.as_ref(),
            )
            .await
        {
            Ok(dynamic_response) => {
                // Detect content type from headers
                let headers = dynamic_response
                    .headers
                    .clone()
                    .unwrap_or_else(|| response_generator.headers.clone());

                let content_type = headers
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
                    .map_or("text/plain", |(_, v)| v.as_str());

                // Determine if content is binary based on content-type
                let is_binary = is_binary_content_type(content_type);

                let (body_value, is_base64) = if is_binary {
                    // Binary content: base64 encode
                    (
                        json!(
                            base64::engine::general_purpose::STANDARD
                                .encode(&dynamic_response.body)
                        ),
                        true,
                    )
                } else {
                    // Text content: try to parse as JSON, otherwise use string
                    let body_str = String::from_utf8_lossy(&dynamic_response.body);
                    let body_val = serde_json::from_str::<serde_json::Value>(&body_str)
                        .unwrap_or_else(|_| serde_json::Value::String(body_str.to_string()));
                    (body_val, false)
                };

                #[allow(clippy::indexing_slicing)]
                {
                    output["rendered"] = json!({
                      "status": dynamic_response.status.map(|s| s.as_u16()).or(Some(mock_match.mock.response.status.as_u16())),
                      "headers": headers,
                      "body": body_value,
                      "body_base64": is_base64,
                    });
                }
            }
            Err(e) => {
                #[allow(clippy::indexing_slicing)]
                {
                    output["render_error"] = json!(e.to_string());
                }
            }
        }
    }

    println!("{}", serde_json::to_string_pretty(&output)?);
    anyhow::ensure!(mock_result.is_some(), "no mock answers {method} {path}");
    Ok(())
}

/// Render the engine's match report: every mock, criterion by criterion.
fn show_debug_matching(
    matcher: &MockMatcher,
    method: &Method,
    path: &str,
    query: Option<&str>,
    headers: &HeaderMap,
    body: Option<&[u8]>,
) {
    let report = matcher.explain(method, path, query, headers, body);

    if report.attempts.is_empty() {
        crate::say!("{}", ui::warning("No mocks loaded"));
        return;
    }

    for attempt in &report.attempts {
        let name = if attempt.matched() {
            ui::success(&attempt.mock_id)
        } else {
            ui::error(&attempt.mock_id)
        };
        let off = if attempt.enabled { "" } else { ", disabled" };
        println!(
            "{name}  {}",
            ui::dim(&format!("priority {}{off}", attempt.priority))
        );
        for outcome in &attempt.outcomes {
            let icon = if outcome.passed {
                CHECK_ICON.green()
            } else {
                CROSS_ICON.red()
            };
            println!("    {icon} {outcome}");
        }

        if !attempt.enabled && attempt.failures().count() == 0 {
            println!(
                "  {} every criterion matches, but the mock is disabled (it has answered as often as `times` says, or was disabled)",
                CROSS_ICON.red()
            );
        }
    }

    if report.matched().is_none()
        && let Some(closest) = report.near_misses(1).first()
    {
        println!("\n{} {closest}", ui::emphasis("closest:"));
    }
}
