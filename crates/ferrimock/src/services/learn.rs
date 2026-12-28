//! Learning an API from recordings — the files that make it answer, written.

use std::path::{Path, PathBuf};

use serde::Serialize;

use super::merge::{self, Conflict};
use crate::recorder::{RecordedInteraction, RecordingSession, load_interactions};
use crate::spec::learn::{AnsweredBy, Language, LearnOptions, LearnedFile, Report, learn};

/// Folder beside the learned files for the traffic they were learned from.
pub const RECORDINGS: &str = "recordings";
/// Folder in that one for the files as they were learned, which is how a change
/// that somebody made shows.
const LEARNED: &str = "learned";
/// What there is to know of it, for whoever reads it.
const REPORT: &str = "report.md";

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
    pub language: Language,
    /// Write over what somebody changed, and forget it.
    pub force: bool,
}

#[derive(Debug, Clone, Default)]
pub struct LearnResult {
    pub report: Report,
    pub files: Vec<LearnedFile>,
    /// Where the files are, when they were written.
    pub written: Vec<PathBuf>,
    /// Places where somebody has changed what was learned otherwise now.
    pub kept: Vec<Kept>,
}

/// A place in a file that stayed as somebody made it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Kept {
    pub file: String,
    #[serde(flatten)]
    pub conflict: Conflict,
}

/// Learn from recordings, and write what came of it.
///
/// The recordings are kept beside the files, and those of the times before are
/// learned from again: what a new one does not show is not forgotten.
pub async fn learn_from(request: &LearnRequest) -> crate::Result<LearnResult> {
    let mut paths = request.recordings.clone();
    if let Some(output) = &request.output {
        let before = output.join(RECORDINGS);
        let is_given = |path: &PathBuf| same_place(path, &before);
        if before.is_dir() && !paths.iter().any(is_given) && recordings_at(&before).is_ok() {
            paths.push(before);
        }
    }
    let mut recordings: Vec<Vec<RecordedInteraction>> = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    let mut sessions = Vec::new();
    for path in &paths {
        for file in recordings_at(path)? {
            let held = load_interactions(&file)
                .await
                .map_err(|e| crate::mp_err!("could not read {}: {e}", file.display()))?;
            // The same recording again is no more traffic.
            let held: Vec<RecordedInteraction> = held
                .into_iter()
                .map(without_secrets)
                .filter(|held| seen.insert(mark_of(held)))
                .collect();
            let is_ours = request
                .output
                .as_ref()
                .is_some_and(|output| file.starts_with(output.join(RECORDINGS)));
            if !is_ours && !held.is_empty() {
                sessions.push(held.clone());
            }
            recordings.push(held);
        }
    }
    let options = LearnOptions {
        name: request.name.clone(),
        domains: request.domains.clone(),
        language: request.language,
    };
    let learned = Box::pin(learn(&recordings, &options)).await?;
    let mut result = LearnResult {
        report: learned.report,
        files: learned.files,
        ..LearnResult::default()
    };
    if let Some(output) = &request.output {
        write(output, &mut result, request.force).await?;
        for session in sessions {
            keep(output, session).await?;
        }
    }
    Ok(result)
}

fn same_place(one: &Path, other: &Path) -> bool {
    let whole = |path: &Path| std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    whole(one) == whole(other)
}

/// The traffic as it is kept: nobody learns anything from a password, and the
/// files are likely to be shared.
fn without_secrets(mut held: RecordedInteraction) -> RecordedInteraction {
    let is_plain = |name: &str| {
        let name = name.to_ascii_lowercase();
        matches!(
            name.as_str(),
            "content-type" | "accept" | "content-encoding"
        )
    };
    held.request.headers.retain(|(name, _)| is_plain(name));
    held.response
        .headers
        .retain(|(name, _)| !name.eq_ignore_ascii_case("set-cookie"));
    held
}

fn mark_of(held: &RecordedInteraction) -> String {
    let request = &held.request;
    format!(
        "{} {} {}{}?{} {}",
        held.timestamp,
        request.method,
        request.origin.as_deref().unwrap_or(""),
        request.uri,
        request.query.as_deref().unwrap_or(""),
        held.response.status
    )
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

/// Keep a recording for the next time.
async fn keep(output: &Path, interactions: Vec<RecordedInteraction>) -> crate::Result<()> {
    use sha2::{Digest as _, Sha256};
    use std::fmt::Write as _;

    let text = serde_json::to_string(&interactions)?;
    let mut id = String::from("learned-");
    for byte in Sha256::digest(text.as_bytes()).iter().take(6) {
        let _ = write!(id, "{byte:02x}");
    }
    let created_at = interactions
        .first()
        .map_or(jiff::Timestamp::UNIX_EPOCH, |held| held.timestamp);
    let session = RecordingSession {
        name: id.clone(),
        id: id.clone(),
        created_at,
        interactions,
    };
    let folder = output.join(RECORDINGS);
    tokio::fs::create_dir_all(&folder).await?;
    let path = folder.join(format!("{id}.json"));
    tokio::fs::write(path, serde_json::to_string_pretty(&session)?).await?;
    Ok(())
}

async fn write(directory: &Path, result: &mut LearnResult, force: bool) -> crate::Result<()> {
    let before = directory.join(RECORDINGS).join(LEARNED);
    let read = async |path: PathBuf| tokio::fs::read(path).await.ok();

    // All that is to be written, before any of it is.
    let mut merged: Vec<(PathBuf, Vec<u8>)> = Vec::new();
    let mut unknown = Vec::new();
    for file in &result.files {
        let path = directory.join(&file.name);
        let there = read(path.clone())
            .await
            .filter(|there| *there != file.content);
        let Some(there) = there.filter(|_| !force) else {
            merged.push((path, file.content.clone()));
            continue;
        };
        let Some(base) = read(before.join(&file.name)).await else {
            unknown.push(path.display().to_string());
            continue;
        };
        merged.push((path, merge_file(file, &base, &there, &mut result.kept)));
    }
    if !unknown.is_empty() {
        return Err(crate::mp_err!(
            "not written, because {} is there and was not learned. Learn into another directory, \
             or write over it with `force`",
            unknown.join(", ")
        ));
    }

    // What nothing is learned for any more goes, unless somebody changed it.
    let names: Vec<&String> = result.files.iter().map(|file| &file.name).collect();
    if let Ok(entries) = std::fs::read_dir(&before) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if !entry.path().is_file() || names.contains(&&name) {
                continue;
            }
            let path = directory.join(&name);
            if read(path.clone()).await == read(entry.path()).await {
                let _ = tokio::fs::remove_file(path).await;
            }
            tokio::fs::remove_file(entry.path()).await?;
        }
    }

    let report = text_of(result);
    let learned = result
        .files
        .iter()
        .map(|file| (before.join(&file.name), file.content.clone()));
    let all = merged.iter().cloned().chain(learned);
    let all = all.chain([(directory.join(REPORT), report.into_bytes())]);
    for (path, content) in all {
        if let Some(parent) = path.parent() {
            tokio::fs::create_dir_all(parent).await?;
        }
        tokio::fs::write(&path, content)
            .await
            .map_err(|e| crate::mp_err!("could not write {}: {e}", path.display()))?;
    }
    result.written = merged.into_iter().map(|(path, _)| path).collect();
    result.written.push(directory.join(REPORT));
    Ok(())
}

/// A learned file with the changes that somebody made to the one before.
fn merge_file(file: &LearnedFile, base: &[u8], there: &[u8], kept: &mut Vec<Kept>) -> Vec<u8> {
    let texts = (
        std::str::from_utf8(base),
        std::str::from_utf8(there),
        std::str::from_utf8(&file.content),
    );
    let (Ok(base), Ok(there), Ok(learned)) = texts else {
        return if base == there {
            file.content.clone()
        } else {
            there.to_vec()
        };
    };
    if Path::new(&file.name)
        .extension()
        .is_some_and(|kind| kind == "json")
        && let Some(records) = merge::records(base, there, learned)
    {
        return crate::config::typescript::records(&records).into_bytes();
    }
    let (text, conflicts) = merge::lines(base, there, learned);
    kept.extend(conflicts.into_iter().map(|conflict| Kept {
        file: file.name.clone(),
        conflict,
    }));
    text.into_bytes()
}

/// The report, for somebody who has to decide what to trust.
fn text_of(result: &LearnResult) -> String {
    use std::fmt::Write as _;

    let report = &result.report;
    let (right, all) = report.replayed();
    let mut text = String::from("# What was learned\n\n");
    let _ = writeln!(
        text,
        "{right} of {all} requests are answered as they were recorded, {} of them from memory.",
        report.remembered()
    );
    for api in &report.apis {
        let origin = api.origin.as_deref();
        let _ = writeln!(text, "\n## {}", origin.unwrap_or(&api.name));
        if !api.entities.is_empty() {
            text.push_str("\n### Records\n\n");
        }
        for entity in &api.entities {
            let _ = write!(text, "- **{}**: {} recorded", entity.name, entity.records);
            if entity.count > entity.records {
                let more = entity.count - entity.records;
                let _ = write!(
                    text,
                    ", and {more} made up, since a list says there are {}",
                    entity.count
                );
            }
            for (field, target) in &entity.links {
                let _ = write!(text, "; `{field}` is a {target}");
            }
            text.push('\n');
        }
        for machine in &api.machines {
            let _ = writeln!(text, "\n### States of `{}`\n", machine.field);
            let _ = writeln!(text, "`{}`\n", machine.states);
            let _ = writeln!(text, "- Seen to be refused: {}", machine.refused.join(", "));
            if !machine.guessed.is_empty() {
                let _ = writeln!(
                    text,
                    "- Refused as well, though nobody has tried: {}",
                    machine.guessed.join(", ")
                );
            }
        }
        let part = |by: AnsweredBy| {
            let operations = api.operations.iter();
            operations.filter(move |operation| operation.answered_by == by)
        };
        for (title, by) in [
            ("Remembers what a client does", AnsweredBy::World),
            (
                "Answers what was recorded, and nothing else",
                AnsweredBy::Recording,
            ),
        ] {
            let mut operations = part(by).peekable();
            if operations.peek().is_none() {
                continue;
            }
            let _ = writeln!(text, "\n### {title}\n");
            for operation in operations {
                let _ = write!(text, "- `{} {}`", operation.method, operation.path);
                if !operation.query.is_empty() {
                    let _ = write!(text, " with `{}`", operation.query.join("`, `"));
                }
                let answerable = operation.requests - operation.refused;
                let _ = write!(text, ": {} of {answerable} as recorded", operation.right);
                if let Some(reason) = &operation.reason {
                    let _ = write!(text, ". Recorded, because {reason}");
                }
                if operation.refused > 0 {
                    let _ = write!(text, ". {} errors are not kept", operation.refused);
                }
                text.push('\n');
            }
        }
    }
    if !result.kept.is_empty() {
        text.push_str(
            "\n## Changes of yours that stayed\n\nWhat was learned is otherwise there:\n",
        );
        for kept in &result.kept {
            let _ = write!(
                text,
                "\n`{}`, line {}:\n\n```\n{}\n```\n",
                kept.file,
                kept.conflict.line,
                kept.conflict.learned.trim_end()
            );
        }
    }
    text
}
