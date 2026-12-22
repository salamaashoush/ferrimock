//! Show mock details

use super::ui;
use anyhow::Context;
use ferrimock::engine::MockRegistry;
use std::path::Path;

pub async fn show_mock(mock_id: &str) -> anyhow::Result<()> {
    let path = crate::config::mocks_dir();
    show_mock_in(std::path::Path::new(&path), mock_id).await
}

/// The lines of a YAML file that declare a mock. Scripts, recordings and the
/// operations of a `serve:` mount have none.
fn as_written(file: &Path, mock_id: &str) -> Option<String> {
    if !matches!(file.extension()?.to_str()?, "yaml" | "yml") {
        return None;
    }
    let text = std::fs::read_to_string(file).ok()?;
    let indent = |line: &str| line.len() - line.trim_start().len();
    let lines: Vec<&str> = text.lines().collect();
    let start = lines.iter().position(|line| {
        line.trim_start()
            .strip_prefix("- id:")
            .is_some_and(|id| id.trim().trim_matches(['"', '\'']) == mock_id)
    })?;
    let depth = indent(lines.get(start)?);
    let rest = lines.get(start + 1..)?;
    let length = rest
        .iter()
        .position(|line| !line.trim().is_empty() && indent(line) <= depth)
        .unwrap_or(rest.len());
    let block = lines.get(start..=start + length)?;
    let dedented: Vec<&str> = block
        .iter()
        .map(|line| line.get(depth..).unwrap_or_default())
        .collect();
    let mut out = dedented.join("\n");
    out.truncate(out.trim_end().len());
    out.push('\n');
    Some(out)
}

/// Print one mock of a file or directory.
pub async fn show_mock_in(path: &std::path::Path, mock_id: &str) -> anyhow::Result<()> {
    let spinner = ui::spinner("Loading mock definition...");
    let registry = MockRegistry::new();
    super::load_path(&registry, path)
        .await
        .context("Failed to load mocks")?;

    let mocks = registry.get_all_mocks();
    let mock_def = mocks
        .iter()
        .find(|m| m.id == mock_id)
        .ok_or_else(|| anyhow::anyhow!("Mock '{mock_id}' not found"))?;

    spinner.finish_and_clear();

    if let Some(file) = &mock_def.source_file
        && let Some(written) = as_written(Path::new(file), mock_id)
    {
        crate::say!("{}", ui::dim(&format!("# {file}")));
        print!("{written}");
        return Ok(());
    }

    println!(
        "{}",
        ui::header(&format!("Mock Definition: {}", mock_def.id))
    );
    crate::say!();
    crate::say!("{}", ui::kv("Priority", &ui::number(mock_def.priority)));
    crate::say!("{}", ui::kv("Enabled", &mock_def.enabled.to_string()));
    crate::say!();

    crate::say!("{}", ui::header("Request Matcher"));
    if !mock_def.request.methods.is_empty() {
        let methods: Vec<String> = mock_def
            .request
            .methods
            .iter()
            .map(|m: &axum::http::Method| m.to_string())
            .collect();
        crate::say!("{}", ui::kv("Methods", &methods.join(", ")));
    }

    if !mock_def.request.url_patterns.is_empty() {
        crate::say!();
        println!("  URL Patterns:");
        for pattern in &mock_def.request.url_patterns {
            crate::say!("{}", ui::list_item(&pattern.to_string()));
        }
    }

    if !mock_def.request.header_matchers.is_empty() {
        crate::say!();
        println!("  Header Matchers:");
        for header in &mock_def.request.header_matchers {
            crate::say!("{}", ui::list_item(&format!("{header:?}")));
        }
    }

    if let Some(ref body_matcher) = mock_def.request.body_matcher {
        crate::say!("{}", ui::kv("Body Matcher", &format!("{body_matcher:?}")));
    }

    if !mock_def.request.query_matchers.is_empty() {
        crate::say!();
        println!("  Query Matchers:");
        for query_matcher in &mock_def.request.query_matchers {
            crate::say!("{}", ui::list_item(&format!("{query_matcher:?}")));
        }
    }

    crate::say!();
    crate::say!("{}", ui::header("Response Generator"));
    println!(
        "{}",
        ui::kv("Status", &ui::number(mock_def.response.status))
    );
    println!(
        "{}",
        ui::kv("Mode", &format!("{:?}", mock_def.response.mode))
    );

    if !mock_def.response.headers.is_empty() {
        crate::say!();
        println!("  Headers:");
        for (key, value) in &mock_def.response.headers {
            crate::say!("{}", ui::list_item(&format!("{key}: {value:?}")));
        }
    }

    if let Some(ref delay) = mock_def.response.delay {
        crate::say!("{}", ui::kv("Delay", &format!("{delay:?}")));
    }

    println!(
        "{}",
        ui::kv("Body Source", &format!("{:?}", mock_def.response.body))
    );

    Ok(())
}
