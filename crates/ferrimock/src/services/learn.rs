//! Learning an API from recordings — the files that make it answer, written.

use std::path::{Path, PathBuf};

use crate::recorder::{RecordedInteraction, load_interactions};
use crate::spec::learn::{LearnOptions, LearnedFile, Report, is_untouched, learn};

/// Folder beside the learned files for the traffic they were learned from.
pub const RECORDINGS: &str = "recordings";

/// Which recordings to learn from, and where to put the result.
#[derive(Debug, Clone, Default)]
pub struct LearnRequest {
    /// Sessions and HAR files, or directories with them.
    pub recordings: Vec<PathBuf>,
    /// Directory for the files. `None` writes none.
    pub output: Option<PathBuf>,
    /// The name of the files, instead of one that is made from the host.
    pub name: Option<String>,
    /// Learn the traffic to these hosts and their subdomains only.
    pub domains: Vec<String>,
    /// Write over files that somebody changed.
    pub force: bool,
}

#[derive(Debug, Clone, Default)]
pub struct LearnResult {
    pub report: Report,
    pub files: Vec<LearnedFile>,
    /// Where the files are, when they were written.
    pub written: Vec<PathBuf>,
}

/// Learn from recordings, and write what came of it.
pub async fn learn_from(request: &LearnRequest) -> crate::Result<LearnResult> {
    let mut interactions: Vec<RecordedInteraction> = Vec::new();
    for path in &request.recordings {
        for file in recordings_at(path)? {
            let held = load_interactions(&file)
                .await
                .map_err(|e| crate::mp_err!("could not read {}: {e}", file.display()))?;
            interactions.extend(held);
        }
    }
    let options = LearnOptions {
        name: request.name.clone(),
        domains: request.domains.clone(),
    };
    let learned = Box::pin(learn(&interactions, &options)).await?;
    let written = match &request.output {
        Some(directory) => write(directory, &learned.files, request.force).await?,
        None => Vec::new(),
    };
    Ok(LearnResult {
        report: learned.report,
        files: learned.files,
        written,
    })
}

/// The recordings in a directory, or the one that a path is.
fn recordings_at(path: &Path) -> crate::Result<Vec<PathBuf>> {
    if !path.is_dir() {
        return Ok(vec![path.to_path_buf()]);
    }
    let mut files = Vec::new();
    for entry in std::fs::read_dir(path)? {
        let file = entry?.path();
        let is_recording = crate::config::is_har_path(&file)
            || file.extension().is_some_and(|extension| {
                extension == "json" || extension == "yaml" || extension == "journal"
            });
        if file.is_file() && is_recording {
            files.push(file);
        }
    }
    if files.is_empty() {
        return Err(crate::mp_err!(
            "there are no recordings in {}",
            path.display()
        ));
    }
    files.sort();
    Ok(files)
}

async fn write(
    directory: &Path,
    files: &[LearnedFile],
    force: bool,
) -> crate::Result<Vec<PathBuf>> {
    let mut changed = Vec::new();
    for file in files {
        let path = directory.join(&file.name);
        let Ok(there) = tokio::fs::read(&path).await else {
            continue;
        };
        let is_ours = there == file.content || std::str::from_utf8(&there).is_ok_and(is_untouched);
        if !is_ours {
            changed.push(path.display().to_string());
        }
    }
    if !changed.is_empty() && !force {
        return Err(crate::mp_err!(
            "not written, because it would undo changes to {}. Keep changes in a file of their \
             own, where a mock wins over what was learned, or write over them with `force`",
            changed.join(", ")
        ));
    }

    let mut written = Vec::new();
    for file in files {
        let path = directory.join(&file.name);
        if let Some(parent) = path.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        tokio::fs::write(&path, &file.content)
            .await
            .map_err(|e| crate::mp_err!("could not write {}: {e}", path.display()))?;
        written.push(path);
    }
    Ok(written)
}
