//! Test mock matching
//!
//! Enhanced mock testing with header/body support and response rendering.

use super::ui;
use base64::Engine;
use colored::Colorize;
use ferrimock::engine::MatchReport;
use ferrimock_ops::{Probe, Probed, Rendered};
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
    let probed = ferrimock_ops::probe(&Probe {
        mocks: Some(
            params
                .mock_file
                .unwrap_or_else(crate::config::mocks_dir)
                .into(),
        ),
        method: params.method_str,
        path: params.path.clone(),
        query: params.query,
        headers: params.headers,
        body: params.body,
        render: params.render,
        explain: params.debug && !params.json,
    })
    .await?;
    if params.json {
        return print_json(&probed, &params.path);
    }

    if let Some(report) = &probed.report {
        show_debug_matching(report);
        crate::say!();
    }
    let Some(mock) = &probed.mock else {
        let hint = if params.debug {
            ""
        } else {
            ". `--explain` says what each one failed on"
        };
        anyhow::bail!("no mock answers {} {}{hint}", probed.method, params.path);
    };
    println!(
        "{}  {}  {}",
        ui::success(&mock.id),
        ui::number(mock.response.status.as_u16()),
        ui::dim(mock.source_file.as_deref().unwrap_or_default())
    );
    for (name, value) in &probed.captures {
        crate::say!("{}", ui::kv(name, value));
    }
    let Some(response) = probed.response else {
        return Ok(());
    };

    let answer = response.map_err(|e| anyhow::anyhow!("the response does not render: {e}"))?;
    crate::say!();
    crate::say!("{}", ui::emphasis(&format!("HTTP {}", answer.status)));
    let rendered = answer.rendered_headers.iter().flatten();
    for (name, value) in answer.headers.iter().chain(rendered) {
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

fn print_json(probed: &Probed, path: &str) -> anyhow::Result<()> {
    let mock = probed.mock.as_deref();
    let captures: serde_json::Map<String, serde_json::Value> = probed
        .captures
        .iter()
        .map(|(name, value)| (name.clone(), json!(value)))
        .collect();
    let mut output = serde_json::Map::from_iter([
        ("matched".to_string(), json!(mock.is_some())),
        ("mock_id".to_string(), json!(mock.map(|m| &m.id))),
        ("priority".to_string(), json!(mock.map(|m| m.priority))),
        (
            "response_status".to_string(),
            json!(mock.map(|m| m.response.status.as_u16())),
        ),
        ("captures".to_string(), captures.into()),
    ]);
    match &probed.response {
        Some(Ok(answer)) => {
            output.insert("rendered".to_string(), rendered_json(answer));
        }
        Some(Err(error)) => {
            output.insert("render_error".to_string(), json!(error));
        }
        None => {}
    }
    println!("{}", serde_json::to_string_pretty(&output)?);
    anyhow::ensure!(
        mock.is_some(),
        "no mock answers {} {}",
        probed.method,
        path.split('?').next().unwrap_or(path)
    );
    Ok(())
}

fn rendered_json(answer: &Rendered) -> serde_json::Value {
    let headers = answer.rendered_headers.as_ref().unwrap_or(&answer.headers);
    let content_type = headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("content-type"))
        .map_or("text/plain", |(_, value)| value.as_str());
    let is_binary = is_binary_content_type(content_type);
    let body = if is_binary {
        json!(base64::engine::general_purpose::STANDARD.encode(&answer.body))
    } else {
        let text = String::from_utf8_lossy(&answer.body);
        serde_json::from_str(&text).unwrap_or_else(|_| json!(text))
    };
    let headers: serde_json::Map<String, serde_json::Value> = headers
        .iter()
        .map(|(name, value)| (name.clone(), json!(value)))
        .collect();
    json!({
        "status": answer.status.as_u16(),
        "headers": headers,
        "body": body,
        "body_base64": is_binary,
    })
}

/// Render the engine's match report: every mock, criterion by criterion.
fn show_debug_matching(report: &MatchReport) {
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
