//! The mocks that answer as a recording did
//!
//! Every format goes through here, at the end of the recording and from all of it: what
//! tells two requests to one URL apart, and which of several answers comes when, is only
//! seen in the others.

use super::mock_recorder::MockRecorder;
use super::types::RecordedInteraction;
use crate::Result;
use crate::config::{Body, MatchConfig, MockConfig, ResponseConfig};
use rustc_hash::{FxHashMap, FxHashSet};
use sha2::{Digest, Sha256};
use std::path::Path;
use std::sync::Arc;

/// A body that has a file of its own, by its name in the folder of the recording.
pub type BodyFile = (String, Vec<u8>);

/// The mocks of these interactions, with ids of `prefix` and a number from `first`, and the files they refer to.
///
/// They are for one host each if `is_scoped`, which is what they are by themselves where
/// there is more than one in them.
pub fn mocks_of(
    interactions: &[RecordedInteraction],
    prefix: &str,
    first: usize,
    strip_delay: bool,
    is_scoped: Option<bool>,
) -> (Vec<MockConfig>, Vec<BodyFile>) {
    let origins: FxHashSet<&str> = interactions
        .iter()
        .filter_map(|interaction| interaction.request.origin.as_deref())
        .collect();
    // One server is whichever a client calls. With more of them it matters which.
    let loader = crate::config::HarLoader::with_options(crate::config::HarLoadOptions {
        url_matching: Some(if is_scoped.unwrap_or(origins.len() > 1) {
            crate::config::UrlMatchingMode::HostScoped
        } else {
            crate::config::UrlMatchingMode::PathOnly
        }),
        ..crate::config::HarLoadOptions::default()
    });

    let mut files = Vec::new();
    let mut mocks: Vec<MockConfig> = interactions
        .iter()
        .enumerate()
        .map(|(at, interaction)| {
            let id = format!("{prefix}{}", first + at);
            mock_of(&loader, id, interaction, strip_delay, &mut files)
        })
        .collect();

    // A tool call and a prompt are told apart by what they ask for, and pinning a part of
    // the body as well would only make them fit less.
    let bodies: Vec<Option<String>> = mocks
        .iter()
        .zip(interactions)
        .map(|(mock, interaction)| {
            let known = mock.match_config.as_ref()?;
            let is_plain = known.mcp.is_none() && known.ai.is_none();
            let request = &interaction.request;
            request.body.clone().filter(|_| is_plain && !request.base64)
        })
        .collect();
    crate::config::request_body_match::discriminate_by_request_body(&mut mocks, &bodies);
    crate::config::har::sequence_repeated_requests(&mut mocks);

    files.sort_unstable();
    files.dedup();
    (mocks, files)
}

pub(super) async fn write_files(folder: &Path, files: &[BodyFile]) -> Result<()> {
    if files.is_empty() {
        return Ok(());
    }
    tokio::fs::create_dir_all(folder.join("bodies")).await?;
    for (name, bytes) in files {
        tokio::fs::write(folder.join(name), bytes).await?;
    }
    Ok(())
}

fn mock_of(
    loader: &crate::config::HarLoader,
    id: String,
    interaction: &RecordedInteraction,
    strip_delay: bool,
    files: &mut Vec<BodyFile>,
) -> MockConfig {
    let (request, response) = (&interaction.request, &interaction.response);
    let body = request.body.as_deref().filter(|_| !request.base64);
    let (path, query) = (&request.uri, request.query.as_deref());

    let graphql = MockRecorder::detect_graphql_request(path, &request.method, body);
    let is_open = graphql.is_none();
    let mcp = is_open
        .then(|| MockRecorder::detect_mcp_request(&request.method, body))
        .flatten();
    let is_open = is_open && mcp.is_none();
    let ai = is_open
        .then(|| MockRecorder::detect_ai_request(path, query, &request.method, body))
        .flatten();

    let events = interaction
        .sse_events
        .as_deref()
        .filter(|events| !events.is_empty());
    let delay = (!strip_delay && events.is_none() && !interaction.duration.is_zero())
        .then(|| format!("{}ms", interaction.duration.as_millis()));

    let spoken = mcp.as_ref().and_then(|asked| {
        MockRecorder::extract_mcp_response_config(asked, &response.body, events, strip_delay)
    });
    let response = if let Some(answer) = spoken {
        ResponseConfig {
            status: None,
            headers: MockRecorder::mcp_extra_headers(&response.headers),
            body: Body::Mcp(Box::new(answer)),
        }
    } else if let Some(events) = events {
        ResponseConfig {
            status: None,
            headers: MockRecorder::sse_extra_headers(&response.headers),
            body: Body::Sse(Box::new(MockRecorder::build_sse_config(
                events,
                strip_delay,
            ))),
        }
    } else {
        let mut headers = answer_headers(&response.headers);
        if mcp.is_some() {
            headers.retain(|name, _| !name.eq_ignore_ascii_case("mcp-session-id"));
        }
        let body = match body_of(interaction, files) {
            (_, Some(file)) => Body::File(file),
            (Some(text), None) => Body::Text(text),
            (None, None) => Body::Unsaid,
        };
        let mut answer = ResponseConfig {
            status: Some(response.status),
            headers,
            body,
        };
        answer.text_to_json();
        answer
    };

    let line = loader.request_line(&request.url());
    MockConfig {
        id: id.into(),
        priority: line.priority,
        match_config: Some(MatchConfig {
            methods: vec![request.method.clone()],
            urls: vec![format!("exact:{}", line.url)],
            host: line.host,
            query: line.query,
            graphql,
            mcp,
            ai,
            ..MatchConfig::default()
        }),
        response_config: Some(response),
        delay,
        recorded_body: body
            .and_then(|body| serde_json::from_str(body).ok())
            .map(Arc::new),
        ..MockConfig::default()
    }
}

/// The headers that are of the answer and not of the connection or the moment.
fn answer_headers(headers: &[(String, String)]) -> FxHashMap<String, String> {
    let mut kept: FxHashMap<String, String> = FxHashMap::default();
    for (name, value) in headers {
        let name = name.to_ascii_lowercase();
        if matches!(
            name.as_str(),
            "content-length" | "transfer-encoding" | "connection" | "keep-alive" | "date" | "age"
        ) {
            continue;
        }
        match kept.entry(name) {
            std::collections::hash_map::Entry::Vacant(free) => {
                free.insert(value.clone());
            }
            // Several cookies are a line each. A list of anything else is one with commas.
            std::collections::hash_map::Entry::Occupied(mut known) => {
                let between = if known.key() == "set-cookie" {
                    "\n"
                } else {
                    ", "
                };
                let known = known.get_mut();
                known.push_str(between);
                known.push_str(value);
            }
        }
    }
    kept
}

/// The body in the mock where that is short text, and else in a file named by what is in
/// it, so that the same picture is there once and two recordings can share a folder.
fn body_of(
    interaction: &RecordedInteraction,
    files: &mut Vec<BodyFile>,
) -> (Option<String>, Option<String>) {
    const LONGEST: usize = 100 * 1024;
    let response = &interaction.response;
    let kind = response.header("content-type").unwrap_or_default();
    let kind = kind.to_ascii_lowercase();
    let is_document = [
        "text/html",
        "text/css",
        "image/",
        "video/",
        "audio/",
        "font/",
        "application/pdf",
        "application/zip",
        "application/octet-stream",
    ]
    .iter()
    .any(|known| kind.starts_with(known));
    if !response.base64 && !is_document && response.body.len() <= LONGEST {
        return (Some(response.body.clone()), None);
    }
    let bytes = response.bytes();
    let name = body_file(&bytes);
    files.push((name.clone(), bytes));
    (None, Some(name))
}

/// Where a body goes that is named by what is in it.
pub fn body_file(bytes: &[u8]) -> String {
    let mut name = String::from("bodies/");
    for byte in Sha256::digest(bytes).iter().take(8) {
        use std::fmt::Write as _;
        let _ = write!(name, "{byte:02x}");
    }
    name.push_str(".body");
    name
}
