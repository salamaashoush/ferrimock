use std::path::{Path, PathBuf};

/// A recording in a directory.
#[derive(Debug, Clone, serde::Serialize)]
pub struct Recording {
    pub path: PathBuf,
    /// In bytes.
    pub size: u64,
    pub modified: Option<jiff::Timestamp>,
}

/// Where recordings are, unless a caller knows better: the `RECORDINGS_DIR`
/// variable, or `mocks/recordings`.
#[must_use]
pub fn recordings_dir() -> String {
    std::env::var("RECORDINGS_DIR").unwrap_or_else(|_| "mocks/recordings".to_string())
}

/// The recordings in `directory`, the newest first.
///
/// # Errors
/// When the directory cannot be read.
pub fn list_recordings(directory: &Path) -> std::io::Result<Vec<Recording>> {
    let mut found: Vec<Recording> = std::fs::read_dir(directory)?
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
        .map(|entry| entry.path())
        .filter(|path| {
            path.extension()
                .and_then(|extension| extension.to_str())
                .is_some_and(|extension| matches!(extension, "json" | "yaml" | "yml"))
        })
        .map(|path| {
            let about = path.metadata().ok();
            Recording {
                size: about.as_ref().map_or(0, std::fs::Metadata::len),
                modified: about
                    .and_then(|about| about.modified().ok())
                    .and_then(|at| jiff::Timestamp::try_from(at).ok()),
                path,
            }
        })
        .collect();
    found.sort_by_key(|recording| std::cmp::Reverse(recording.modified));
    Ok(found)
}
