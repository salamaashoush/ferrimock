//! Semantic HAR and mock collection diff command.

use super::ui;
use anyhow::Context;
use clap::{Args, ValueHint};
use comfy_table::{Cell, Color};
use ferrimock::engine::har_diff::{
    DiffOptions, DiffReport, SchemaChange, SchemaChangeKind, is_breaking_status_change,
};
use ferrimock::services::diff as diff_service;
use std::fmt::Write as _;

/// Compare two recordings or collections for breaking changes
///
/// For two OpenAPI documents use `ferrimock check spec`.
///
/// Examples:
///   ferrimock diff before.har after.har
///   ferrimock diff before.har after.har --ignore-volatile --fail-on-breaking
#[derive(Args, Debug, Clone)]
#[command(verbatim_doc_comment)]
pub struct DiffCommand {
    /// Recording, mock file or directory to compare with
    #[arg(value_name = "OLD", value_hint = ValueHint::AnyPath)]
    pub left: String,

    /// Recording, mock file or directory that replaces it
    #[arg(value_name = "NEW", value_hint = ValueHint::AnyPath)]
    pub right: String,

    /// Fail when a change would break clients
    #[arg(long)]
    pub fail_on_breaking: bool,

    /// Ignore values that differ every time: ids, times, tokens
    #[arg(long)]
    pub ignore_volatile: bool,

    /// Ignore this response header (repeatable)
    #[arg(long = "ignore-header", value_name = "NAME")]
    pub ignore_headers: Vec<String>,

    /// Report answers that got slower by this many percent
    #[arg(long, value_name = "PERCENT", default_value_t = 50.0)]
    pub latency_threshold: f64,

    /// How to print the result
    #[arg(short = 'f', long, value_enum, default_value_t)]
    pub format: super::mocks::TextOrJson,
}

/// Execute `ferrimock diff`.
pub async fn execute(cmd: DiffCommand) -> anyhow::Result<()> {
    let options = build_diff_options(&cmd);
    let output = diff_service::diff(diff_service::DiffInput {
        left: cmd.left.clone(),
        right: cmd.right.clone(),
        options,
    })
    .await
    .map_err(|e| anyhow::anyhow!(e))
    .with_context(|| format!("Failed to diff '{}' against '{}'", cmd.left, cmd.right))?;

    if cmd.format == super::mocks::TextOrJson::Json {
        let rendered = serde_json::to_string_pretty(&output.report)
            .context("Failed to serialize diff report as JSON")?;
        println!("{rendered}");
    } else {
        let rendered = render_human_report(&cmd.left, &cmd.right, &output.report);
        print!("{rendered}");
    }

    if cmd.fail_on_breaking && output.report.breaking_count > 0 {
        anyhow::bail!(
            "Detected {} breaking change(s) between '{}' and '{}'",
            output.report.breaking_count,
            cmd.left,
            cmd.right
        );
    }

    Ok(())
}

fn build_diff_options(cmd: &DiffCommand) -> DiffOptions {
    let mut options = DiffOptions {
        ignore_volatile_values: cmd.ignore_volatile,
        latency_regression_pct: cmd.latency_threshold,
        ..DiffOptions::default()
    };
    for header in &cmd.ignore_headers {
        let normalized = header.trim().to_ascii_lowercase();
        if !normalized.is_empty() {
            options.ignore_headers.insert(normalized);
        }
    }
    options
}

/// Format a [`DiffReport`] as a crisp human-readable summary and table.
#[must_use]
pub fn render_human_report(left: &str, right: &str, report: &DiffReport) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "{}", ui::header("Semantic API Diff"));
    let _ = writeln!(out, "{}", ui::kv("Baseline", &ui::path(left)));
    let _ = writeln!(out, "{}", ui::kv("Candidate", &ui::path(right)));
    let _ = writeln!(out);

    let s = &report.summary;
    let _ = writeln!(
        out,
        "{}",
        ui::kv(
            "Endpoints",
            &format!(
                "{} -> {} ({} added, {} removed, {} changed, {} unchanged)",
                ui::number(s.left_endpoints),
                ui::number(s.right_endpoints),
                s.added_endpoints,
                s.removed_endpoints,
                s.changed_endpoints,
                s.unchanged_endpoints,
            )
        )
    );
    let _ = writeln!(
        out,
        "{}",
        ui::kv(
            "Breaking",
            &if report.breaking_count > 0 {
                ui::error(&format!("{} breaking change(s)", report.breaking_count))
            } else {
                ui::success("0 breaking changes")
            }
        )
    );
    let _ = writeln!(out);

    if report.is_empty() {
        let _ = writeln!(out, "{}", ui::success("No differences detected."));
        return out;
    }

    let mut table = ui::table();
    table.set_header(vec![
        ui::table_header("Severity"),
        ui::table_header("Endpoint"),
        ui::table_header("Category"),
        ui::table_header("Details"),
    ]);

    for ep in &report.removed {
        table.add_row(vec![
            Cell::new("BREAKING").fg(Color::Red),
            ui::table_emphasis_cell(&ep.to_string()),
            Cell::new("endpoint").fg(Color::Red),
            Cell::new("Endpoint removed from candidate").fg(Color::Red),
        ]);
    }

    for ep in &report.added {
        table.add_row(vec![
            Cell::new("ADDED").fg(Color::Green),
            ui::table_emphasis_cell(&ep.to_string()),
            Cell::new("endpoint").fg(Color::Green),
            Cell::new("New endpoint added in candidate").fg(Color::Green),
        ]);
    }

    for diff in &report.changed {
        let ep_label = diff.endpoint.to_string();

        if let Some((l_status, r_status)) = diff.status_change {
            let breaking = is_breaking_status_change(l_status, r_status);
            let severity = if breaking {
                Cell::new("BREAKING").fg(Color::Red)
            } else {
                Cell::new("CHANGED").fg(Color::Yellow)
            };
            table.add_row(vec![
                severity,
                ui::table_emphasis_cell(&ep_label),
                Cell::new("status"),
                Cell::new(format!("{l_status} -> {r_status}")),
            ]);
        }

        for sc in &diff.schema_changes {
            let severity = if sc.breaking {
                Cell::new("BREAKING").fg(Color::Red)
            } else {
                Cell::new("INFO").fg(Color::Cyan)
            };
            table.add_row(vec![
                severity,
                ui::table_emphasis_cell(&ep_label),
                Cell::new("schema"),
                Cell::new(format_schema_change(sc)),
            ]);
        }

        for vd in &diff.value_diffs {
            let ptr = display_pointer(&vd.pointer);
            table.add_row(vec![
                Cell::new("CHANGED").fg(Color::Yellow),
                ui::table_emphasis_cell(&ep_label),
                Cell::new("value"),
                Cell::new(format!(
                    "{ptr}: {} -> {}",
                    truncate_value(&vd.left),
                    truncate_value(&vd.right)
                )),
            ]);
        }

        for hd in &diff.header_diffs {
            let detail = match (&hd.left, &hd.right) {
                (Some(l), Some(r)) => format!("{}: \"{l}\" -> \"{r}\"", hd.name),
                (Some(l), None) => format!("{}: removed (was \"{l}\")", hd.name),
                (None, Some(r)) => format!("{}: added (\"{r}\")", hd.name),
                (None, None) => hd.name.clone(),
            };
            table.add_row(vec![
                Cell::new("CHANGED").fg(Color::Yellow),
                ui::table_emphasis_cell(&ep_label),
                Cell::new("header"),
                Cell::new(detail),
            ]);
        }

        if let Some((l_ms, r_ms)) = diff.latency_delta_ms {
            let pct = if l_ms > 0.0 {
                format!(" (+{:.1}%)", ((r_ms - l_ms) / l_ms) * 100.0)
            } else {
                String::new()
            };
            table.add_row(vec![
                Cell::new("SLOW").fg(Color::Yellow),
                ui::table_emphasis_cell(&ep_label),
                Cell::new("latency"),
                Cell::new(format!("{l_ms:.1}ms -> {r_ms:.1}ms{pct}")),
            ]);
        }
    }

    let _ = writeln!(out, "{table}");
    out
}

fn format_schema_change(sc: &SchemaChange) -> String {
    let ptr = display_pointer(&sc.pointer);
    match &sc.kind {
        SchemaChangeKind::RemovedField => format!("{ptr}: field removed"),
        SchemaChangeKind::AddedField => format!("{ptr}: field added"),
        SchemaChangeKind::TypeChanged { from, to } => format!("{ptr}: type {from} -> {to}"),
        SchemaChangeKind::NullabilityChanged {
            was_nullable,
            now_nullable,
        } => {
            if !was_nullable && *now_nullable {
                format!("{ptr}: non-null -> null")
            } else {
                format!("{ptr}: null -> non-null")
            }
        }
    }
}

fn display_pointer(pointer: &str) -> &str {
    if pointer.is_empty() {
        "<root>"
    } else {
        pointer
    }
}

fn truncate_value(val: &serde_json::Value) -> String {
    const MAX_LEN: usize = 48;
    let rendered = val.to_string();
    if rendered.chars().count() <= MAX_LEN {
        rendered
    } else {
        let prefix: String = rendered.chars().take(MAX_LEN - 1).collect();
        format!("{prefix}…")
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn sample_har(body: &str, status: i64) -> String {
        serde_json::json!({
            "log": {
                "version": "1.2",
                "creator": { "name": "test", "version": "1.0" },
                "entries": [{
                    "startedDateTime": "2026-01-01T00:00:00Z",
                    "time": 10.0,
                    "request": {
                        "method": "GET",
                        "url": "https://api.example.com/v1/orders",
                        "httpVersion": "HTTP/1.1",
                        "cookies": [],
                        "headers": [],
                        "queryString": [],
                        "headersSize": -1,
                        "bodySize": 0
                    },
                    "response": {
                        "status": status,
                        "statusText": "OK",
                        "httpVersion": "HTTP/1.1",
                        "cookies": [],
                        "headers": [],
                        "content": {
                            "size": body.len(),
                            "mimeType": "application/json",
                            "text": body
                        },
                        "redirectURL": "",
                        "headersSize": -1,
                        "bodySize": body.len()
                    },
                    "cache": {},
                    "timings": { "send": 0.0, "wait": 10.0, "receive": 0.0 }
                }]
            }
        })
        .to_string()
    }

    #[tokio::test]
    async fn fail_on_breaking_returns_err_when_breaking_changes_present() {
        let dir = tempfile::tempdir().expect("tempdir");
        let left = dir.path().join("left.har");
        let right = dir.path().join("right.har");
        tokio::fs::write(&left, sample_har(r#"{"price":10}"#, 200))
            .await
            .expect("write left");
        tokio::fs::write(&right, sample_har(r#"{"price":"10"}"#, 200))
            .await
            .expect("write right");

        let res = execute(DiffCommand {
            left: left.to_string_lossy().into_owned(),
            right: right.to_string_lossy().into_owned(),
            format: crate::commands::mocks::TextOrJson::Json,
            fail_on_breaking: true,
            ignore_volatile: false,
            ignore_headers: vec![],
            latency_threshold: 50.0,
        })
        .await;
        assert!(
            res.is_err(),
            "expected error when --fail-on-breaking is set"
        );
    }

    #[test]
    fn render_human_report_includes_pointer_and_breaking_label() {
        let left = sample_har(r#"{"data":{"items":[{"price":10}]}}"#, 200);
        let right = sample_har(r#"{"data":{"items":[{"price":"10"}]}}"#, 200);
        let report =
            ferrimock::engine::diff_har_strs(&left, &right, &DiffOptions::default()).expect("diff");
        let rendered = render_human_report("left.har", "right.har", &report);
        assert!(rendered.contains("BREAKING"));
        assert!(rendered.contains("/data/items/0/price"));
        assert!(rendered.contains("type number -> string"));
    }
}
