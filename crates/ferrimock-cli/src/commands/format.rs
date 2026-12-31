//! Mock file formatting

use super::ui;
use std::path::Path;

pub fn format_mocks(
    path: Option<String>,
    check: bool,
    stdin: bool,
    file_format: Option<&str>,
) -> anyhow::Result<()> {
    // stdin mode: read from stdin, format, write to stdout
    if stdin {
        return format_stdin_as(file_format);
    }

    let input_path = path.unwrap_or_else(crate::config::mocks_dir);
    let files = ferrimock_ops::format_mocks(Path::new(&input_path), check)?;
    if files.is_empty() {
        crate::say!("{}", ui::warning("No mock files found"));
        return Ok(());
    }

    let (mut changed, mut already, mut unformatted, mut failed) = (0, 0, 0, 0);
    for file in &files {
        for reference in &file.changed_references {
            let name = reference
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("unknown");
            println!("  {} {}", ui::success("formatted external"), ui::path(name));
        }
        for (mock_id, error) in &file.failed_references {
            println!(
                "  {} formatting a file of mock {mock_id}: {error}",
                ui::warning("warn")
            );
        }
        let name = file
            .path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("unknown");
        if let Some(error) = &file.error {
            println!("{} {error}", ui::error(name));
            failed += 1;
        } else if !file.changed {
            already += 1;
        } else if check {
            println!("{}", ui::warning(name));
            unformatted += 1;
        } else {
            println!("{}", ui::success(name));
            changed += 1;
        }
    }

    anyhow::ensure!(
        unformatted == 0,
        "{} not in the canonical layout: run `ferrimock format`",
        ui::count(unformatted, "file")
    );
    anyhow::ensure!(
        failed == 0,
        "{} could not be read",
        ui::count(failed, "file")
    );
    crate::say!(
        "{}",
        ui::dim(&format!("{changed} changed, {already} in order already"))
    );
    Ok(())
}

/// Format stdin to stdout, or fail when `check` is on and it would change.
pub fn format_stdin(check: bool) -> anyhow::Result<()> {
    let content = std::io::read_to_string(std::io::stdin())?;
    let is_json = content.trim_start().starts_with(['{', '[']);
    let formatted = ferrimock_ops::format_text(&content, if is_json { "json" } else { "yaml" })?;
    if check {
        anyhow::ensure!(formatted == content, "stdin is not in the canonical layout");
        return Ok(());
    }
    print!("{formatted}");
    Ok(())
}

fn format_stdin_as(file_format: Option<&str>) -> anyhow::Result<()> {
    let Some(fmt @ ("json" | "yaml" | "yml")) = file_format else {
        anyhow::bail!("Cannot determine format: use --file-format with json, yaml, or yml");
    };
    let content = std::io::read_to_string(std::io::stdin())?;
    print!("{}", ferrimock_ops::format_text(&content, fmt)?);
    Ok(())
}
