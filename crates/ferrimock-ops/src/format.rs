use std::path::{Path, PathBuf};

use ferrimock::config::{MockCollectionConfig, format_body};
use ferrimock::services::format::{FormatContentInput, format_content};

/// What became of one mock file.
#[derive(Debug, Clone, serde::Serialize)]
pub struct FormattedFile {
    pub path: PathBuf,
    /// Whether the file was not in the canonical layout. It is now, unless this
    /// was only a check.
    pub changed: bool,
    /// Why it could not be formatted.
    pub error: Option<String>,
    /// Files that its mocks name, such as templates, which changed too.
    pub changed_references: Vec<PathBuf>,
    /// References that could not be formatted, by the id of their mock.
    pub failed_references: Vec<(String, String)>,
}

/// `content` in the canonical layout. `format` is `json`, `yaml` or `yml`.
///
/// # Errors
/// When the content is not of that format.
pub fn format_text(content: &str, format: &str) -> anyhow::Result<String> {
    Ok(format_content(FormatContentInput {
        content: content.to_string(),
        file_format: format.to_string(),
    })?)
}

/// Rewrite a mock file, or those of a directory, in the canonical layout. With
/// `check`, only say which are not in it.
///
/// # Errors
/// When there is nothing at `path`. What is wrong with one file is in its result.
pub fn format_mocks(path: &Path, check: bool) -> anyhow::Result<Vec<FormattedFile>> {
    anyhow::ensure!(path.exists(), "Path does not exist: {}", path.display());
    Ok(mock_files(path)?
        .into_iter()
        .map(|path| {
            let mut file = FormattedFile {
                path,
                changed: false,
                error: None,
                changed_references: Vec::new(),
                failed_references: Vec::new(),
            };
            if let Err(error) = format_file(&mut file, check) {
                file.error = Some(error.to_string());
            }
            file
        })
        .collect())
}

fn mock_files(path: &Path) -> std::io::Result<Vec<PathBuf>> {
    if path.is_file() {
        return Ok(vec![path.to_path_buf()]);
    }
    let mut files: Vec<PathBuf> = std::fs::read_dir(path)?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.is_file() && !ferrimock::config::is_records_path(path))
        .filter(|path| {
            let extension = path.extension().and_then(|e| e.to_str());
            matches!(extension, Some("json" | "yaml" | "yml"))
        })
        .collect();
    files.sort();
    Ok(files)
}

fn format_file(file: &mut FormattedFile, check: bool) -> anyhow::Result<()> {
    let original = std::fs::read_to_string(&file.path)?;
    let Some(extension @ ("json" | "yaml" | "yml")) =
        file.path.extension().and_then(|e| e.to_str())
    else {
        anyhow::bail!("Unsupported file format");
    };
    let formatted = format_text(&original, extension)?;
    let config = MockCollectionConfig::from_text(&original, extension)?;
    let directory = file.path.parent().map(Path::to_path_buf);
    if let Some(directory) = directory {
        format_references(file, &config, &directory, check);
    }
    file.changed = original != formatted;
    if file.changed && !check {
        std::fs::write(&file.path, &formatted)?;
    }
    Ok(())
}

/// Format the files that `file` and `template: { file }` name.
fn format_references(
    file: &mut FormattedFile,
    config: &MockCollectionConfig,
    directory: &Path,
    check: bool,
) {
    for mock in &config.mocks {
        let Some(response) = &mock.response_config else {
            continue;
        };
        let template = response.template_file().map(|path| (path, true));
        let body = response
            .file()
            .filter(|path| !path.starts_with("data:"))
            .map(|path| (path, false));
        for (path, is_template) in template.into_iter().chain(body) {
            let path = directory.join(path);
            match format_reference(&path, is_template, check) {
                Ok(true) if !check => file.changed_references.push(path),
                Ok(_) => {}
                Err(error) => file
                    .failed_references
                    .push((mock.id.to_string(), error.to_string())),
            }
        }
    }
}

/// Whether the file was not in the canonical layout. Templates and JSON have one.
fn format_reference(path: &Path, is_template: bool, check: bool) -> anyhow::Result<bool> {
    // Loading the mocks says that it is missing.
    if !path.exists() {
        return Ok(false);
    }
    let original = std::fs::read_to_string(path)?;
    let formatted = if is_template {
        format_body(&original)
    } else {
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            return Ok(false);
        }
        let Ok(value) = serde_json::from_str::<serde_json::Value>(&original) else {
            return Ok(false);
        };
        let mut pretty = serde_json::to_string_pretty(&value)?;
        pretty.push('\n');
        pretty
    };
    if original == formatted {
        return Ok(false);
    }
    if !check {
        std::fs::write(path, &formatted)?;
    }
    Ok(true)
}
